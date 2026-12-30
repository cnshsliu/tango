//! Local owner handoff. No editor process, shell command or worker credential
//! crosses the RPC boundary. The owner explicitly releases the durable hold.
use super::*;
use crate::{paths::SwarmRoot, task_workspace};

pub(super) fn latest(conn: &Connection, task: &str) -> Result<Option<Value>, RpcError> {
    conn.query_row("SELECT package_json,outcome,note,ended_at_ms FROM human_handoffs
        WHERE task_id=?1 ORDER BY version DESC LIMIT 1", [task], |r| {
        let mut pack = parse_json(&r.get::<_,String>(0)?);
        pack["outcome"] = json!(r.get::<_,Option<String>>(1)?);
        pack["note"] = json!(r.get::<_,Option<String>>(2)?);
        pack["endedAtMs"] = json!(r.get::<_,Option<i64>>(3)?);
        Ok(pack)
    }).optional().map_err(internal)
}

pub(super) fn control(tx: &Transaction<'_>, root: &SwarmRoot, args: &Value, now: i64, back: bool) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let p = obj(args)?;
    if p.keys().any(|k| !(matches!(k.as_str(), "swarmId" | "taskId") || back && matches!(k.as_str(),"version"|"outcome"|"note"|"editorClosed"))) {
        return Err(RpcError::new(ErrorCode::Forbidden,"unexpected owner handoff field"));
    }
    let swarm = req_str(p,"swarmId")?;
    let task = req_str(p,"taskId")?;
    let outcome = if back { req_str(p,"outcome")? } else { "" };
    let abandon = outcome == "abandon";
    let mut events = vec![];
    if !abandon && (swarm_state(tx,swarm)?.0 != "running" || has_non_running_ancestor(tx,swarm)?) {
        return Err(conflict("handoff requires a running swarm"));
    }
    if !back { interrupt::advance(tx,task,now,&mut events)?; }
    let (lease_id,general): (String,bool) = tx.query_row(
        "SELECT l.lease_id,t.workspace_kind='general' FROM tasks t JOIN task_interrupts i ON i.task_id=t.id
        JOIN task_leases l ON l.lease_id=i.lease_id AND l.task_id=t.id AND l.attempt=t.attempt
        WHERE t.id=?1 AND t.swarm_id=?2 AND t.status='paused' AND t.lease_id IS NULL AND i.resume=0
        AND NOT EXISTS(SELECT 1 FROM task_leases WHERE task_id=t.id AND status='active')
        AND NOT EXISTS(SELECT 1 FROM task_writers WHERE task_id=t.id AND ended_at_ms IS NULL)
        AND (t.workspace_kind='general' OR (t.branch IS NOT NULL AND t.worktree_path='worktrees/'||t.swarm_id||'/'||t.id))",
        params![task,swarm], |r| Ok((r.get(0)?,r.get(1)?))).optional().map_err(internal)?
        .ok_or_else(||conflict("pause this local task and wait for writer exit first"))?;
    let lease = load_lease(tx,&lease_id)?;
    let previous = latest(tx,task)?;
    let active = previous.as_ref().is_some_and(|v| v["endedAtMs"].is_null());
    if active != back { return Err(conflict("unexpected workspace owner")); }
    let last = previous.as_ref().and_then(|v|v["version"].as_i64()).unwrap_or(0);
    let version = if back {last} else {last+1};
    let owner = direct::owner(swarm);
    let mut record = json!({"swarmId":swarm,"taskId":task,"version":version,"owner":owner,"attempt":lease.attempt,"memberId":lease.member_id});
    let resolve = || if general {
        task_workspace::resolve_general_workspace(root,swarm,task,lease.attempt)
    } else { task_workspace::resolve_git_workspace(root,swarm,task) }.map_err(conflict);
    if !back {
        let path = resolve()?;
        let detail = get_task(tx,args)?;
        let pack = json!({"schemaVersion":1,"version":version,"startedAtMs":now,"owner":owner,
            "swarmId":swarm,"taskId":task,"attempt":lease.attempt,"memberId":lease.member_id,
            "task":detail["task"],"dependencies":detail["dependencies"],"deliverables":detail["deliverables"],
            "workspaceKind":if general {"general"} else {"git"},"workspace":path,"editorArgv":["code","--new-window",path]});
        tx.execute("INSERT INTO human_handoffs(task_id,version,package_json,started_at_ms) VALUES(?1,?2,?3,?4)",params![task,version,pack.to_string(),now]).map_err(tx_err)?;
        events.push(NewEvent::new("task.human_takeover",record));
        return Ok((pack,events));
    }
    if args["version"].as_i64()!=Some(last) || args["editorClosed"]!=true {
        return Err(conflict("current version and explicit editorClosed confirmation required"));
    }
    let note = if abandon {opt_str(p,"note").unwrap_or("")} else {req_str(p,"note")?};
    if note.len()>4000 || !matches!(outcome,"review"|"partial"|"plan"|"abandon") {return Err(invalid("invalid outcome or handback note"));}
    if !abandon {
        let path = resolve()?;
        if outcome=="review" {
            let mut submission = json!({"taskId":task,"summary":note,"evidence":{"humanOwner":owner,"handoffVersion":version}});
            let mut added = if general {
                let text = task_workspace::read_report_file(&path).map_err(conflict)?.ok_or_else(||conflict("missing report.md"))?;
                let digest = crate::objects::sha256_hex(text.as_bytes());
                submission["kind"]=json!("report");
                submission["digest"]=json!(digest);
                submission["refUri"]=json!(format!("cas:sha256:{digest}"));
                let (value,changes)=add_deliverable(tx,&submission,now)?;
                crate::reports::publish(tx,root,&submission["taskId"],&text,now,value,changes)?.1
            } else {
                let git = |args: &[&str]| crate::delivery::git(&path,args).map_err(conflict);
                if previous.as_ref().unwrap()["task"]["branch"] != git(&["symbolic-ref","--short","HEAD"])? || !git(&["--no-optional-locks","-c","core.fsmonitor=false","status","--porcelain"] )?.is_empty() {
                    return Err(conflict("commit changes on the assigned task branch before review"));
                }
                let sha = git(&["rev-parse","--verify","HEAD^{commit}"])?;
                submission["kind"]=json!("commit");
                submission["refUri"]=json!(format!("git:{sha}"));
                submission["evidence"]["commit"]=json!(sha);
                add_deliverable(tx,&submission,now)?.1
            };
            events.append(&mut added);
        }
    }
    tx.execute("UPDATE human_handoffs SET ended_at_ms=?3,outcome=?4,note=?5 WHERE task_id=?1 AND version=?2 AND ended_at_ms IS NULL",params![task,version,now,outcome,note]).map_err(tx_err)?;
    record["outcome"]=json!(outcome);
    events.push(NewEvent::new("task.handback",record.clone()));
    match outcome {
        "review" => events.extend(finish_attempt(tx,&lease,now,true)?.1),
        "partial"|"plan" => {
            let payload = json!({"kind":"supplement","text":format!("Human handback v{version} ({outcome}): {note}"),"version":version});
            let (msg,mail)=direct::enqueue(tx,swarm,&lease.member_id,Some(task),"supplement","request",2,&uuid_v4(),&payload.to_string(),now)?;
            events.extend(mail);
            tx.execute("UPDATE task_interrupts SET message_id=?2 WHERE task_id=?1",params![task,msg["messageId"].as_str()]).map_err(tx_err)?;
            events.extend(interrupt::control(tx,&json!({"swarmId":swarm,"taskId":task}),now,true)?.1);
        }
        _ => {} // Abandon releases human ownership but preserves the explicit pause.
    }
    record["status"]=json!(tx.query_row("SELECT status FROM tasks WHERE id=?1",[task],|r|r.get::<_,String>(0)).map_err(internal)?);
    Ok((record,events))
}
