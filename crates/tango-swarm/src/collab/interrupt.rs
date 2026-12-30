//! Owner-only local task interruptions. The durable row is both a dispatch
//! interlock and a continuation of an existing attempt, not a free retry.
use super::*;

pub(super) fn control(tx: &Transaction<'_>, params: &Value, now: i64, resume: bool) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let p = obj(params)?;
    if p.keys().any(|k| !matches!(k.as_str(), "swarmId" | "taskId")) {
        return Err(RpcError::new(ErrorCode::Forbidden, "owner task control expects swarmId and taskId only"));
    }
    let swarm = req_str(p, "swarmId")?;
    let task = req_str(p, "taskId")?;
    let mut events = vec![];
    if resume {
        let changed = tx.execute("UPDATE task_interrupts SET resume=1 WHERE task_id=?1 AND resume=0
            AND NOT EXISTS (SELECT 1 FROM human_handoffs WHERE task_id=?1 AND ended_at_ms IS NULL)
            AND EXISTS (SELECT 1 FROM tasks WHERE id=?1 AND swarm_id=?2 AND status='paused')", params![task,swarm]).map_err(tx_err)?;
        if changed != 1 { return Err(conflict("task is not on owner hold")); }
        events.push(NewEvent::new("task.resume_requested", params.clone()));
        advance(tx, task, now, &mut events)?;
    } else {
        request(tx, swarm, task, None, now, &mut events)?;
    }
    let status: String = tx.query_row("SELECT status FROM tasks WHERE id=?1", [task], |r|r.get(0)).map_err(internal)?;
    Ok((json!({"taskId":task,"status":status}), events))
}

pub(super) fn request(tx: &Transaction<'_>, swarm: &str, task: &str, message: Option<&str>, now: i64, events: &mut Vec<NewEvent>) -> Result<(), RpcError> {
    let changed = tx.execute("INSERT INTO task_interrupts(task_id,lease_id,message_id,resume)
        SELECT t.id,l.lease_id,?3,?3 IS NOT NULL FROM tasks t JOIN task_leases l ON l.lease_id=t.lease_id
        JOIN swarm_members m ON m.id=l.member_id JOIN swarms s ON s.id=t.swarm_id
        WHERE t.id=?1 AND t.swarm_id=?2 AND t.status IN ('assigned','in_progress') AND s.state='running'
        AND l.status='active' AND l.expires_at_ms>?4 AND l.runtime_epoch=?5 AND l.task_id=t.id
        AND m.node_id IS NULL AND m.id=t.assignee_member_id AND t.pause_requested_at_ms IS NULL",
        params![task,swarm,message,now,runtime_lease_epoch(tx)]).map_err(tx_err)?;
    if changed != 1 { return Err(conflict("expected an active local task without a pending interruption")); }
    tx.execute("UPDATE tasks SET status='paused',pause_requested_at_ms=?2,updated_at_ms=?2 WHERE id=?1",params![task,now]).map_err(tx_err)?;
    events.push(NewEvent::new("task.cooperative_pause_requested",json!({"swarmId":swarm,"taskId":task,"messageId":message,"reason":if message.is_some(){"steer"}else{"owner"},"workspaceRetained":true})));
    advance(tx, task, now, events)
}

// A lease ack (or timeout) alone never proves that the workspace is safe.
// writerEnd also covers the race where the worker exited before seeing pause.
pub(super) fn advance(tx: &Transaction<'_>, task: &str, now: i64, events: &mut Vec<NewEvent>) -> Result<(), RpcError> {
    if active_writer_on_task(tx, task)? { return Ok(()); }
    let row: Option<(String,String,String,bool,bool)> = tx.query_row("SELECT t.swarm_id,l.member_id,l.lease_id,l.status='active',i.resume
        FROM task_interrupts i JOIN task_leases l ON l.lease_id=i.lease_id JOIN tasks t ON t.id=i.task_id
        WHERE t.id=?1 AND t.status='paused' AND (t.lease_id IS NULL OR t.lease_id=i.lease_id)
        AND NOT EXISTS(SELECT 1 FROM task_leases WHERE task_id=t.id AND status='active' AND lease_id!=i.lease_id)", [task], |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).optional().map_err(internal)?;
    let Some((swarm,member,lease,active,resume)) = row else { return Ok(()); };
    if active {
        end_lease(tx,&lease,"revoked",now)?;
        tx.execute("UPDATE swarm_members SET status='idle',updated_at_ms=?2 WHERE id=?1 AND status='busy'",params![member,now]).map_err(tx_err)?;
        events.push(NewEvent::new("lease.revoked",json!({"swarmId":swarm,"taskId":task,"leaseId":lease,"reason":"owner_pause"})));
    }
    if tx.execute("UPDATE tasks SET lease_id=NULL,assignee_member_id=NULL,updated_at_ms=?2 WHERE id=?1 AND lease_id IS NOT NULL",params![task,now]).map_err(tx_err)? == 1 {
        events.push(NewEvent::new("task.paused",json!({"swarmId":swarm,"taskId":task,"workspaceRetained":true,"reason":"owner_pause"})));
    }
    if resume && swarm_state(tx,&swarm)?.0 == "running" {
        tx.execute("UPDATE tasks SET status='pending',updated_at_ms=?2 WHERE id=?1",params![task,now]).map_err(tx_err)?;
        schedule_swarm(tx,&swarm,now,events)?;
    }
    Ok(())
}

pub(super) fn sweep(tx: &Transaction<'_>, now: i64, events: &mut Vec<NewEvent>) -> Result<(), RpcError> {
    let mut stmt = tx.prepare("SELECT i.task_id FROM task_interrupts i JOIN tasks t ON t.id=i.task_id
        JOIN swarms s ON s.id=t.swarm_id WHERE t.status='paused' AND s.state='running'
        AND (t.lease_id IS NOT NULL OR (i.resume AND (t.budget_cny<=0 OR t.spent_cny<t.budget_cny-1e-9)))").map_err(internal)?;
    let tasks = stmt.query_map([], |r|r.get::<_,String>(0)).map_err(internal)?.collect::<Result<Vec<_>,_>>().map_err(internal)?;
    for task in tasks { advance(tx,&task,now,events)?; }
    Ok(())
}
