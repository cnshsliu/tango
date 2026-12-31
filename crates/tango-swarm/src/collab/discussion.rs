//! Owner-authored, single-round fan-out. No scheduler or model calls here.
use super::*;

pub(super) fn post(
    tx: &Transaction<'_>,
    args: &Value,
    now: i64,
) -> Result<(Value, Vec<NewEvent>), RpcError> {
    let p = obj(args)?;
    let kind = req_str(p, "kind")?;
    let intent = match kind {
        "broadcast" => "notification",
        "meeting" => "request",
        "decision" => "decision",
        _ => return Err(invalid("unknown discussion kind")),
    };
    for k in p.keys() {
        match k.as_str() {
            "swarmId" | "goalVersion" | "kind" | "text" | "idempotencyKey" => (),
            "taskId" if kind != "decision" => (),
            "memberIds" if kind == "meeting" => (),
            "threadId" | "expectedVersion" | "ownerMemberId" | "conditions" if kind == "decision" => (),
            _ => {
                return Err(RpcError::new(
                    ErrorCode::Forbidden,
                    "unexpected owner discussion field",
                ))
            }
        }
    }
    let swarm = req_str(p, "swarmId")?;
    let key = req_str(p, "idempotencyKey")?;
    let text = req_str(p, "text")?;
    let goal = opt_i64(p, "goalVersion", 0)?;
    if key.len() > 128 || text.len() > 2048 || goal < 1 {
        return Err(invalid("invalid discussion size or goalVersion"));
    }
    let mut recipients = string_list(p.get("memberIds"), "memberIds")?;
    recipients.sort();
    if kind == "meeting"
        && (!(2..=8).contains(&recipients.len()) || recipients.windows(2).any(|w| w[0] == w[1]))
    {
        return Err(invalid("select 2–8 distinct members"));
    }
    let mut request = p.clone();
    if kind == "meeting" {
        request.insert("memberIds".into(), json!(recipients));
    }
    request.remove("idempotencyKey");
    let request = Value::Object(request).to_string();
    let prior = tx.query_row("SELECT thread_id,version,json_array_length(audience_json),request_json FROM discussion_posts WHERE swarm_id=?1 AND idempotency_key=?2",params![swarm,key],|r|Ok((r.get::<_,String>(0)?,r.get::<_,i64>(1)?,r.get::<_,i64>(2)?,r.get::<_,String>(3)?))).optional().map_err(internal)?;
    if let Some((thread, version, count, saved)) = prior {
        if saved != request {
            return Err(conflict("discussion key reused"));
        }
        return Ok((
            json!({"threadId":thread,"version":version,"recipientCount":count,"duplicate":true}),
            vec![],
        ));
    }
    let open:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM swarms WHERE id=?1 AND goal_version=?2 AND state IN ('created','running','paused'))",params![swarm,goal],|r|r.get(0)).map_err(internal)?;
    if !open {
        return Err(conflict("closed swarm or stale goal"));
    }
    let (recent,repeat):(i64,bool)=tx.query_row("SELECT count(*),coalesce(max(request_json=?3),0) FROM discussion_posts WHERE swarm_id=?1 AND created_at_ms>?2",params![swarm,now-60_000,request],|r|Ok((r.get(0)?,r.get(1)?))).map_err(internal)?;
    if recent >= 8 || repeat {
        return Err(conflict("duplicate discussion or rate limit"));
    }

    let (thread, version, task) = if kind == "decision" {
        let thread = req_str(p, "threadId")?;
        let (last,task,audience):(i64,Option<String>,String)=tx.query_row("SELECT version,task_id,audience_json FROM discussion_posts WHERE swarm_id=?1 AND thread_id=?2 AND goal_version=?3 ORDER BY version DESC LIMIT 1",params![swarm,thread,goal],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional().map_err(internal)?.ok_or_else(||not_found("no current discussion"))?;
        if last != opt_i64(p, "expectedVersion", 0)? || last >= 16 {
            return Err(conflict("stale or full discussion"));
        }
        recipients = string_list(Some(&parse_json(&audience)), "audience")?;
        (thread.to_owned(), last + 1, task)
    } else {
        let task = p
            .get("taskId")
            .map(|_| req_str(p, "taskId").map(str::to_owned))
            .transpose()?;
        if let Some(id) = &task {
            let valid: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM tasks WHERE swarm_id=?1 AND id=?2)",
                    params![swarm, id],
                    |r| r.get(0),
                )
                .map_err(internal)?;
            if !valid {
                return Err(not_found("unknown discussion task"));
            }
        }
        if kind == "broadcast" {
            let audience:String=tx.query_row("SELECT json_group_array(id) FROM (SELECT id FROM swarm_members WHERE swarm_id=?1 AND status!='stopped' ORDER BY id LIMIT 33)",[swarm],|r|r.get(0)).map_err(internal)?;
            recipients = string_list(Some(&parse_json(&audience)), "audience")?;
        }
        (format!("thread-{}", uuid_v4()), 1, task)
    };
    if !(1..=32).contains(&recipients.len()) {
        return Err(invalid("expected 1–32 recipients"));
    }
    let audience = json!(recipients).to_string();
    let count:i64=tx.query_row("SELECT count(*) FROM swarm_members WHERE swarm_id=?1 AND id IN (SELECT value FROM json_each(?2)) AND (status!='stopped' OR ?3='decision')",params![swarm,audience,kind],|r|r.get(0)).map_err(internal)?;
    if count != recipients.len() as i64 {
        return Err(invalid("invalid discussion audience"));
    }
    let mut decision_owner: Option<String> = None;
    let mut conditions: Vec<String> = Vec::new();
    if kind == "decision" {
        decision_owner = opt_str(p, "ownerMemberId").map(str::to_string);
        if let Some(owner) = &decision_owner {
            let valid: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM swarm_members WHERE swarm_id=?1 AND id=?2 AND status!='stopped')",
                params![swarm, owner], |r| r.get(0),
            ).map_err(internal)?;
            if !valid { return Err(invalid("decision owner must be an active member of this swarm")); }
        }
        if let Some(value) = p.get("conditions") {
            let list = value.as_array().ok_or_else(|| invalid("conditions must be an array of strings"))?;
            if list.len() > 16 { return Err(invalid("at most 16 decision conditions")); }
            for item in list {
                let text = item.as_str().map(str::trim).filter(|s| !s.is_empty())
                    .ok_or_else(|| invalid("each decision condition must be a non-empty string"))?;
                if text.len() > 512 { return Err(invalid("decision condition too long")); }
                conditions.push(text.to_string());
            }
        }
    }
    tx.execute("INSERT INTO discussion_posts(swarm_id,thread_id,version,goal_version,task_id,request_json,audience_json,idempotency_key,created_at_ms) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",params![swarm,thread,version,goal,task,request,audience,key,now]).map_err(tx_err)?;
    let payload=json!({"threadId":thread,"version":version,"goalVersion":goal,"taskId":task,"kind":kind,"text":text,
        "ownerMemberId":decision_owner,"conditions":conditions}).to_string();
    let mut events = vec![NewEvent::new(
        "message.discussion",
        json!({"swarmId":swarm,"taskId":task,"threadId":thread,"version":version,"goalVersion":goal,"kind":kind,
            "owner":direct::owner(swarm),"memberIds":recipients,
            "decisionOwnerMemberId":decision_owner,"conditions":conditions}),
    )];
    // The post owns idempotency. Use opaque transport keys so a client cannot
    // pre-claim a future revision's predictable per-recipient key.
    for member in &recipients {
        let (_, mail) = direct::enqueue(
            tx,
            swarm,
            member,
            task.as_deref(),
            kind,
            intent,
            0,
            &format!("discussion-{}", uuid_v4()),
            &payload,
            now,
        )?;
        events.extend(mail);
    }
    Ok((
        json!({"threadId":thread,"version":version,"recipientCount":count,"duplicate":false,
            "decisionOwnerMemberId":decision_owner,"conditions":conditions}),
        events,
    ))
}
