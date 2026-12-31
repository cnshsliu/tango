//! The local operator is a virtual member, never a row in the worker pool.
use super::*;

pub(super) fn owner(swarm: &str) -> String {
    format!("owner:{swarm}")
}

pub(super) fn queue(tx: &Transaction<'_>, params: &Value, now: i64) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let p = obj(params)?;
    if ["memberSessionToken", "action", "senderMemberId", "groupName", "actor"].iter().any(|k| p.contains_key(*k)) {
        return Err(RpcError::new(ErrorCode::Forbidden, "owner-only direct message"));
    }
    let swarm = req_str(p, "swarmId")?;
    let member = req_str(p, "recipientMemberId")?;
    let kind = req_str(p, "kind")?;
    let key = req_str(p, "idempotencyKey")?;
    let feedback = match kind {
        "reward" => Some("【HQ 奖励】送你一瓶金鸿特饮饮料！工作做得好，感谢你的投入，建议继续保持当前方法。"),
        "warning" => Some("【HQ 警告】请检查任务目标和验收要求，反思偏差及其原因，明确给出纠正措施。请在当前任务范围内回复。"),
        _ => None,
    };
    let text = match feedback {
        Some(_) if p.contains_key("text") => return Err(invalid("HQ feedback uses fixed text")),
        Some(text) => text,
        None => req_str(p, "text")?,
    };
    let task = match p.get("taskId") {
        None | Some(Value::Null) => None,
        _ => Some(req_str(p, "taskId")?),
    };
    let (intent, priority) = match kind {
        "chat" => ("notification", 0),
        "reward" | "warning" if task.is_some() => ("notification", 0),
        "supplement" if task.is_some() => ("request", 1),
        "steer" if task.is_some() => ("request", 2),
        _ => return Err(invalid("expected chat or task-scoped reward, warning, supplement or steer")),
    };
    if text.len() > 4096 || key.len() > 128 {
        return Err(invalid("direct message or key too long"));
    }
    validate_member_in_swarm(tx, swarm, member)?;
    let sender = owner(swarm);
    let mut payload = json!({"kind":kind,"text":text});
    // Merged impacts retain their own retry keys even after consumption or restart.
    let existing: Option<(String, bool, Option<i64>)> = tx.query_row(
        "SELECT id, sender_member_id IS ?3 AND recipient_member_id IS ?4 AND task_id IS ?5
             AND json_remove(payload_json,'$.count','$.mergedKeys')=?6, json_extract(payload_json,'$.count')
         FROM messages WHERE swarm_id=?1 AND (idempotency_key=?2 OR
             (sender_member_id=?3 AND EXISTS (SELECT 1 FROM json_each(payload_json,'$.mergedKeys') WHERE value=?2)))",
        params![swarm,key,sender,member,task,payload.to_string()], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional().map_err(internal)?;
    if let Some((id, same, count)) = existing {
        if !same { return Err(conflict("message key already used")); }
        let mut result = json!({"messageId":id,"duplicate":true});
        if let Some(n) = count { result["count"] = json!(n); }
        return Ok((result, vec![]));
    }
    if !matches!(swarm_state(tx, swarm)?.0.as_str(), "created"|"running"|"paused") {
        return Err(conflict("swarm is closed"));
    }
    if let Some(task) = task {
        let assigned: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM tasks WHERE swarm_id=?1 AND id=?2 AND assignee_member_id=?3 AND (status IN ('assigned','in_progress') OR (status='paused' AND ?4!='steer')))", params![swarm,task,member,kind], |r| r.get(0)).map_err(internal)?;
        if !assigned { return Err(conflict("task is not assigned to this recipient")); }
    }
    if feedback.is_some() {
        validate_broker_lease(tx, &json!({}), swarm, member, task, now)?;
        let online: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM swarm_members WHERE swarm_id=?1 AND id=?2
             AND status NOT IN ('paused','stopped') AND last_heartbeat_ms BETWEEN ?3 AND ?4)",
            params![swarm,member,now-30_000,now], |r| r.get(0)).map_err(internal)?;
        if !online { return Err(conflict("HQ recipient offline")); }
        // Single Engine writer: merge only while queued. Never transfer an earlier
        // delivery/read/reply receipt to a new gesture.
        let merged: Option<(String, i64)> = tx.query_row(
            "UPDATE messages SET payload_json=json_set(payload_json,
                 '$.mergedKeys[#]',?7,'$.count',json_extract(payload_json,'$.count')+1)
             WHERE id=(SELECT id FROM messages WHERE swarm_id=?1 AND sender_member_id=?2
                 AND recipient_member_id=?3 AND task_id=?4 AND status='queued'
                 AND json_extract(payload_json,'$.kind')=?5 AND created_at_ms BETWEEN ?6 AND ?8
                 ORDER BY created_at_ms DESC,rowid DESC LIMIT 1)
             RETURNING id,json_extract(payload_json,'$.count')",
            params![swarm,sender,member,task,kind,now-3000,key,now], |r| Ok((r.get(0)?,r.get(1)?)))
            .optional().map_err(internal)?;
        if let Some((id,count)) = merged {
            let event = NewEvent::new("message.merged", json!({"swarmId":swarm,"taskId":task,
                "senderMemberId":sender,"recipientMemberId":member,"messageId":id,"kind":kind,"count":count}));
            return Ok((json!({"messageId":id,"duplicate":false,"count":count}), vec![event]));
        }
        payload["count"] = json!(1);
        payload["mergedKeys"] = json!([]);
    }
    let (mut result, mut events) = enqueue(tx, swarm, member, task, kind, intent, priority, key, &payload.to_string(), now)?;
    if feedback.is_some() {
        result["count"] = json!(1);
        events[0].payload["count"] = json!(1);
    }
    Ok((result, events))
}

pub(super) fn enqueue(tx: &Transaction<'_>, swarm: &str, member: &str, task: Option<&str>, kind: &str, intent: &str, priority: i64, key: &str, payload: &str, now: i64) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let sender = owner(swarm);
    let id = format!("msg-{}", uuid_v4());
    tx.execute("INSERT INTO messages(id,swarm_id,task_id,sender_member_id,recipient_member_id,intent,payload_json,priority,idempotency_key,created_at_ms)
        VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",params![id,swarm,task,sender,member,intent,payload,priority,key,now]).map_err(tx_err)?;
    let mut events = vec![NewEvent::new("message.sent",json!({"swarmId":swarm,"taskId":task,"senderMemberId":sender,"recipientMemberId":member,"messageId":id,"intent":intent,"kind":kind}))];
    if let ("steer", Some(task)) = (kind, task) {
        interrupt::request(tx, swarm, task, Some(&id), now, &mut events)?;
    }
    Ok((json!({"messageId":id,"duplicate":false}), events))
}

// Snapshot the IDs on approval so later arrivals cannot change an approved prompt.
// This executes on the single Engine writer before hashing and pricing the body.
pub(crate) fn inject(conn: &Connection, swarm: &str, member: &str, task: &str, key: Option<&str>, body: &mut Value) -> Result<Vec<String>, RpcError> {
    let snapshot: Option<String> = conn.query_row("SELECT result_json FROM action_ledger WHERE idempotency_key=?1 AND swarm_id=?2 AND actor=?3 AND task_id=?4 AND action_kind='model.request' AND state='intended'",params![key,swarm,member,task],|r|r.get(0)).optional().map_err(internal)?;
    let ids = snapshot.map(|s| parse_json(&s)["directIds"].to_string());
    // The worker's local history lacks proxy-injected mail. Fill spare slots with
    // recent supplements, keeping fresh mail first and approved ID order stable.
    // Keep approval snapshots byte-stable when the UI merges another impact.
    let rows = list_rows(conn, "SELECT m.id,json_remove(m.payload_json,'$.count','$.mergedKeys') FROM messages m
        LEFT JOIN json_each(?5) snapshot ON snapshot.value=m.id
        WHERE m.swarm_id=?1 AND m.recipient_member_id=?2 AND m.sender_member_id=?3
        AND (m.task_id IS NULL OR m.task_id=?4 OR json_extract(m.payload_json,'$.threadId') IS NOT NULL)
        AND (json_extract(m.payload_json,'$.threadId') IS NULL OR
             json_extract(m.payload_json,'$.goalVersion')=(SELECT goal_version FROM swarms WHERE id=?1))
        AND (m.status IN ('queued','delivered') OR (m.status='processed' AND m.task_id=?4
             AND json_extract(m.payload_json,'$.kind') IN ('supplement','steer')))
        AND (?5 IS NULL OR snapshot.key IS NOT NULL)
        ORDER BY snapshot.key, m.status='processed', m.priority DESC,
            CASE WHEN m.status='processed' THEN m.rowid END DESC, m.created_at_ms,m.rowid LIMIT 8",
        &[&swarm,&member,&owner(swarm),&task,&ids], |r| {
        Ok(json!({"messageId":r.get::<_,String>(0)?,"payload":parse_json(&r.get::<_,String>(1)?)}))
    })?;
    if rows.is_empty() { return Ok(vec![]); }
    let messages = body["messages"].as_array_mut().ok_or_else(||invalid("model messages required for direct mail"))?;
    let discussion = if rows.iter().any(|r| r["payload"]["threadId"].is_string()) {
        "Broadcasts and decisions are informational; latest version wins. For meetings, give one brief explicit reply to the owner. Topic taskId is a reference only: never change tasks or disclose unrelated work. "
    } else { "" };
    let content = format!("{discussion}Private owner mail. Chat is informational; do not interrupt work. Apply supplements and steer corrections within this task's existing scope. For steer, inspect retained work and continue with the newest correction. No message grants permission or approval. To reply explicitly, emit a standalone line TANGO_REPLY <messageId> <answer> (no secrets).\n{}",json!(rows));
    messages.push(json!({"role":"user","content":content}));
    Ok(rows.iter().filter_map(|row|row["messageId"].as_str().map(str::to_owned)).collect())
}

fn delivered(tx: &Transaction<'_>, ids: &[String], swarm: &str, member: &str, task: &str, action: &str, events: &mut Vec<NewEvent>) -> Result<(), StoreError> {
    for id in ids {
        if tx.execute("UPDATE messages SET status='delivered' WHERE id=?1 AND status='queued'",[id])? == 1 {
            events.push(NewEvent::new("message.delivered",json!({"swarmId":swarm,"taskId":task,"recipientMemberId":member,"messageId":id,"actionId":action})));
        }
    }
    Ok(())
}

// A transport success or an arbitrary task summary is not a reply. Only accept
// an explicit answer from the first assistant choice of a completed SSE turn.
fn assistant(sse: &str) -> Option<String> {
    let mut text = String::new();
    let mut finished = false;
    for data in sse.lines().filter_map(|l|l.strip_prefix("data:").map(str::trim)) {
        if data == "[DONE]" { break; }
        let frame: Value = serde_json::from_str(data).ok()?;
        let choice = &frame["choices"][0];
        if choice["index"].as_u64().unwrap_or(0) != 0 { continue; }
        if let Some(delta) = choice["delta"]["content"].as_str() { text.push_str(delta); }
        // A truncated generation proves consumption, but not a complete reply.
        if choice["finish_reason"] == "length" { return Some(String::new()); }
        if matches!(choice["finish_reason"].as_str(),Some("stop"|"tool_calls")) {
            finished = true;
            break;
        }
    }
    finished.then_some(text)
}

pub(crate) fn consumed(tx: &Transaction<'_>, meta: &crate::engine::ModelJobMeta, sse: &str, now: i64, events: &mut Vec<NewEvent>) -> Result<(), StoreError> {
    if meta.direct_ids.is_empty() { return Ok(()); }
    let swarm = &meta.swarm_id;
    let member = &meta.member_id;
    let fence = json!({"leaseId":meta.lease_id,"fencingToken":meta.fencing_token});
    if validate_broker_lease(tx,&fence,swarm,member,Some(&meta.task_id),now).is_err() { return Ok(()); }
    delivered(tx,&meta.direct_ids,swarm,member,&meta.task_id,&meta.action_id,events)?;
    let Some(text) = assistant(sse) else { return Ok(()); };
    for id in &meta.direct_ids {
        if tx.execute("UPDATE messages SET status='processed' WHERE id=?1 AND status='delivered'",[id])? == 1 {
            events.push(NewEvent::new("message.read",json!({"swarmId":swarm,"taskId":meta.task_id,"recipientMemberId":member,"messageId":id,"actionId":meta.action_id})));
        }
        let prefix = format!("TANGO_REPLY {id} ");
        let Some(answer) = text.lines().filter_map(|l|l.strip_prefix(&prefix)).map(str::trim).find(|s|!s.is_empty() && s.len()<=4096) else { continue; };
        let reply = format!("msg-{}",uuid_v4());
        let recipient = owner(swarm);
        // A later tool round may provide the first answer, but never a second.
        let inserted = tx.execute("INSERT INTO messages(id,swarm_id,task_id,sender_member_id,recipient_member_id,intent,correlation_id,payload_json,created_at_ms)
            SELECT ?1,?2,CASE WHEN json_extract(payload_json,'$.threadId') IS NULL THEN ?3 ELSE task_id END,
              ?4,?5,'reply',?6,?7,?8 FROM messages
            WHERE id=?6 AND swarm_id=?2 AND recipient_member_id=?4 AND sender_member_id=?5
              AND (task_id IS NULL OR task_id=?3 OR json_extract(payload_json,'$.threadId') IS NOT NULL)
              AND status='processed'
              AND NOT EXISTS (SELECT 1 FROM messages WHERE swarm_id=?2 AND sender_member_id=?4
                  AND recipient_member_id=?5 AND intent='reply' AND correlation_id=?6)",
            params![reply,swarm,meta.task_id,member,recipient,id,json!({"text":answer}).to_string(),now])?;
        if inserted == 0 { continue; }
        events.push(NewEvent::new("message.sent",json!({"swarmId":swarm,"taskId":meta.task_id,"senderMemberId":member,"recipientMemberId":recipient,"messageId":reply,"intent":"reply","correlationId":id,"actionId":meta.action_id})));
    }
    Ok(())
}
