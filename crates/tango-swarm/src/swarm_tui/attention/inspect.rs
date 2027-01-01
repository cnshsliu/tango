//! Recheck full IDs on the RPC thread before navigating or confirming.
use super::*;
use attention::{Key, Kind};

pub(super) fn same_request(old: &Value, new: &Value) -> bool {
    ["swarmId", "approvalId"].iter().all(|k| old[*k].as_str().is_some_and(|s| !s.is_empty()))
        && old["status"] == "pending" && new["status"] == "pending"
        && ["swarmId", "approvalId", "taskId", "kind", "requestedBy", "subject", "createdAtMs"]
            .iter().all(|k| old[*k] == new[*k])
}

pub(super) fn approval_lines(a:&Value,goal:&str,decision:Option<bool>,scroll:usize,width:usize,height:usize)->Vec<String> {
    if height==0 { return Vec::new(); }
    let brief=&a["subject"]["decisionBrief"];
    let requested=a["requestedBy"].as_str().unwrap_or("requester unknown");
    let scope=brief["scope"].as_str().or(a["subject"]["scope"].as_str()).unwrap_or("scope unknown");
    let why=brief["why"].as_str().or(a["reason"].as_str()).unwrap_or("reason unknown");
    let impact=brief["impact"].as_str().unwrap_or("impact unknown");
    let duration=brief["grantType"].as_str().or(a["grantType"].as_str()).unwrap_or("duration unknown");
    let mut lines=vec![format!("Approval {} · {}",text(a,"approvalId"),goal),
        format!("Requester: {requested}"), format!("Kind: {}",a["kind"].as_str().unwrap_or("kind unknown")),
        format!("Scope: {scope}"),format!("Why: {why}"),format!("Impact: {impact}"),
        format!("Duration: {duration}")];
    if let Some(task) = a["taskId"].as_str() { lines.push(format!("Task: {task}")); }
    if !a["subject"].is_null() && brief.is_null() { lines.push(format!("Subject: {}",a["subject"])); }
    let mut wrapped=Vec::new();
    for line in lines {
        let mut row=String::new();
        let mut cells=0;
        for c in line.chars() {
            let c=if c.is_control() {' '} else {c};
            let w=c.width().unwrap_or(0);
            if cells+w>width && !row.is_empty() { wrapped.push(std::mem::take(&mut row)); cells=0; }
            row.push(c); cells+=w;
        }
        wrapped.push(row);
    }
    let n=height.saturating_sub(2);
    let start=scroll.min(wrapped.len().saturating_sub(n));
    let mut out=wrapped.iter().skip(start).take(n).map(|s|truncate(s,width)).collect::<Vec<_>>();
    out.resize(n,String::new());
    let prompt=match decision {
        Some(true)=>format!("Confirm APPROVE {} · y authorizes · Esc cancels",text(a,"approvalId")),
        Some(false)=>format!("Confirm DENY {} · y rejects · Esc cancels",text(a,"approvalId")),
        None=>"a approve · d deny · ↑↓ scroll · Esc close · 0 Attention".into(),
    };
    out.push(truncate(&prompt,width));
    out.push(truncate("Runtime permissions still apply",width));
    out.truncate(height); out
}

pub(super) fn decide(client: &Client, approved: bool, pinned: Value) -> String {
    let changed = "Request changed — not sent; review again";
    let id = text(&pinned, "approvalId");
    let args = json!({"swarmId":pinned["swarmId"]});
    let project = match client.request("swarm.get", args.clone()) {
        Ok(v) => v,
        Err(e) => return format!("Not sent: {e}"),
    };
    if project["swarm"]["swarmId"] != pinned["swarmId"] || !matches!(project["swarm"]["state"].as_str(),
        Some("running"|"paused"|"created"|"pause_requested")) { return changed.into(); }
    match client.request("approval.list", args) {
        Ok(v) if v["approvals"].as_array().is_some_and(|rows| rows.iter().any(|a| same_request(&pinned,a))) => (),
        Ok(_) => return changed.into(),
        Err(e) => return format!("Not sent: {e}"),
    }
    let reason = if approved { "approved in swarm TUI" } else { "denied in swarm TUI" };
    match client.request("approval.decide",json!({"approvalId":id,"approved":approved,
        "decidedBy":"tui-user","reason":reason})) {
        Ok(v) => format!("Approval {} → {}", short(&id), text(&v,"status")),
        Err(e) if e.code != tango_swarm::protocol::ErrorCode::Internal => format!("Decision refused: {e}"),
        Err(e) => format!("Outcome unknown — refresh before retrying: {e}"),
    }
}

#[derive(Debug)]
pub(super) enum Detail { Approval(Value), Owner(Box<owner::Desk>) }

pub(super) fn open(client:&Client,key:&Key)->Result<Detail,String> {
    let (sid,kind,target)=key;
    let read=|method:&str,args| client.request(method,args).map_err(|e|e.to_string());
    let args=json!({"swarmId":sid});
    let list=read("swarm.list",json!({}))?;
    let current=list["swarms"].as_array().into_iter().flatten().find(|s|s["swarmId"]==*sid)
        .ok_or_else(||"Project changed — inspect again".to_string())?;
    if matches!(current["state"].as_str(),Some("completed"|"cancelled"|"failed")) {
        return Err("Project closed — inspect again".into());
    }
    let bundle=read("swarm.get",args.clone())?;
    if bundle["swarm"]["swarmId"]!=*sid || bundle["swarm"]["state"]!=current["state"] {
        return Err("Project changed — inspect again".into());
    }
    let approvals=read("approval.list",args.clone())?;
    let mut evidence=attention::Evidence { now_ms:tango_swarm::util::now_ms(),
        swarms:list,approvals:Some(approvals.clone()),
        swarm_get:[(sid.clone(),bundle.clone())].into(),task_get:Default::default(),finish_preview:Default::default() };
    let fact=match kind {
        Kind::Approval=>Value::Null,
        Kind::Pause if target==sid=>bundle,
        Kind::Pause|Kind::Stall=>{let task=read("task.get",json!({"taskId":target}))?;
            if task["task"]["swarmId"].as_str()!=Some(sid) || task["task"]["taskId"].as_str()!=Some(target) {
                return Err("Task scope changed — inspect again".into());
            }
            evidence.task_get.insert((sid.clone(),target.clone()),task.clone()); task},
        Kind::Acceptance=>{let p=read("swarm.finishPreview",args)?;
            evidence.finish_preview.insert(sid.clone(),p.clone()); p},
    };
    if !attention::project(&evidence).rows.iter().any(|r|&r.key==key) {
        return Err("Item changed — select again".into());
    }
    if *kind==Kind::Approval {
        return approvals["approvals"].as_array().into_iter().flatten()
            .find(|a|a["swarmId"]==*sid&&a["approvalId"]==*target&&a["status"]=="pending")
            .cloned().map(Detail::Approval).ok_or_else(||"Approval changed".into());
    }
    let mut desk=owner::Desk::open(client,sid.clone());
    desk.focus(key,fact)?;
    Ok(Detail::Owner(Box::new(desk)))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn attention_decision_identity() {
        let a=json!({"approvalId":"a","swarmId":"s","status":"pending","subject":{"scope":"read"}});
        assert!(same_request(&a,&a));
        for (field,changed) in [("approvalId",json!("b")),("swarmId",json!("x")),
            ("status",json!("approved")),("subject",json!({"scope":"write"}))] {
            let mut other=a.clone(); other[field]=changed; assert!(!same_request(&a,&other));
        }
        assert!(!same_request(&Value::Null,&Value::Null));
    }
    #[test]
    fn approval_detail_shows_consequences_and_scope() {
        let a=json!({"requestedBy":"qa","subject":{"decisionBrief":{
            "scope":"fixture only","impact":"read report","grantType":"one-time"}}});
        let lines=approval_lines(&a,"Needs owner",Some(false),0,80,18);
        let rendered=lines.join("\n");
        for label in ["fixture only","Needs owner","read report","qa","one-time","kind unknown","Confirm DENY"] {
            assert!(rendered.contains(label),"{rendered}");
        }
        assert_eq!(approval_lines(&a,"",None,0,0,0).len(),0);
        let mut long = a.clone();
        long["subject"]["decisionBrief"]["scope"] = json!(format!("{} END", "read ".repeat(32)));
        assert!(approval_lines(&long,"",None,0,24,30).join("\n").contains("END"));
        assert!(approval_lines(&long,"",Some(true),0,32,4).join("\n").contains("Confirm APPROVE"));
    }
}
