//! Attention queue facts, ordering and identities.
use super::*;

#[derive(Clone,Copy,Debug,Eq,PartialEq,Ord,PartialOrd)]
pub(super) enum Kind { Approval, Pause, Stall, Acceptance }
pub(super) type Key = (String, Kind, String);
#[derive(Clone,Debug)]
pub(super) struct Row { pub key: Key, pub at: Option<i64>, pub reason: String, pub action: &'static str }

pub(super) fn row(kind: Kind, swarm: &str, target: &str, at: Option<i64>) -> Row {
    Row { key: (swarm.into(),kind,target.into()), at, reason: String::new(),
        action: match kind { Kind::Approval => "Review scope", Kind::Pause => "Inspect pause",
            Kind::Stall => "Inspect progress", Kind::Acceptance => "Check evidence" } }
}

pub(super) fn ordered(mut rows: Vec<Row>) -> Vec<Row> {
    rows.sort_by(|a,b| (a.key.1,a.at.unwrap_or(i64::MAX),&a.key)
        .cmp(&(b.key.1,b.at.unwrap_or(i64::MAX),&b.key)));
    let mut seen = std::collections::BTreeSet::new();
    rows.retain(|r| seen.insert(r.key.clone()));
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attention_order() {
        let items = vec![row(Kind::Pause,"b","b",Some(1)),
            row(Kind::Approval,"a","ap2",None), row(Kind::Approval,"b","ap1",Some(9)),
            row(Kind::Approval,"b","ap1",Some(9))];
        let items = ordered(items);
        assert_eq!(items.iter().map(|r| r.key.2.as_str()).collect::<Vec<_>>(), ["ap1","ap2","b"]);
    }
}
