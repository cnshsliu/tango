//! Per-prompt limits. Recognize narrow, self-contained requests, not arbitrary short prompts.
use serde_json::{json, Value};
use std::time::{Duration, Instant};

#[derive(Default)]
pub(crate) struct Scope {
    end: Option<Instant>,
    used: bool,
    git: bool,
}

fn lookup(text: &str) -> Option<bool> {
    if text.len() > 240 || text.contains(['\n', ';', '；']) { return None; }
    let text = text.trim().trim_end_matches(['?', '？', '.', '。', '!']).to_lowercase();
    let s = text.trim_start_matches("请").trim_start_matches("帮我").trim();
    // A second instruction or a request for analysis is not a simple inventory.
    if ["并", "然后", "之后", "顺便", "分析", "为什么", "怎么", "如何", "解释", "检查", "修", "删", "改", "创建", "清理", "运行", "执行", "提交", "合并", "推送", "测试", "发布", "构建", "安装", "对比", "整理", "收尾", "详细", "，", ",", "&"].iter().any(|x| s.contains(x)) {return None;}
    let git = ["branch", "worktree", "work tree", "git status", "git log", "分支", "工作树", "工作区状态", "仓库状态", "git 状态"].iter().any(|x| s.contains(x));
    let inventory = git || ["files", "folders", "directories", "文件", "目录", "进程", "processes"].iter().any(|x| s.contains(x));
    if !inventory {return None;}
    let words = s.split(|c: char| !c.is_ascii_alphabetic()).filter(|w| !w.is_empty());
    if !words.clone().all(|w| matches!(w, "what"|"which"|"are"|"is"|"the"|"there"|"do"|"we"|"have"|"for"|"this"|"project"|"repository"|"repo"|"in"|"my"|"our"|"local"|"remote"|"current"|"all"|"existing"|"git"|"status"|"log"|"branch"|"branches"|"work"|"tree"|"trees"|"worktree"|"worktrees"|"and"|"please"|"just"|"show"|"me"|"list"|"out"|"files"|"directories"|"folders"|"processes"|"running"|"here"|"how"|"many"|"of"|"a"|"give"|"ls"|"pwd")) {return None;}
    let question = ["what ","which ","how many ","list ","show ","give me ","有哪些","有什么","几个","多少","列出","列一下","看一下","看看","查看","什么分支","哪个分支","什么状态"].iter().any(|q| s.contains(q));
    (question || matches!(s,"git status"|"git log"|"git branch"|"git worktree list"|"git 状态"|"工作区状态"|"仓库状态")).then_some(git)
}

// Parse a small positive grammar. Never trust a command prefix (git branch -D writes),
// shell quoting, arbitrary options, redirects, substitutions or a background flag.
fn probe(command: &str, git: bool) -> Option<String> {
    if command.len() > 300 || command.contains(['\n','\r']) { return None; }
    let mut parts = Vec::new();
    for part in command.split("&&").flat_map(|s| s.split(';')) {
        if parts.len() >= 4 {return None;}
        let words: Vec<_> = part.split_ascii_whitespace().collect();
        let allowed = match words.as_slice() {
            ["git", "worktree", "list", args @ ..] => args.iter().all(|a| matches!(*a,"--porcelain"|"-v"|"--verbose")),
            ["git", "branch", args @ ..] => args.iter().all(|a| matches!(*a,"--list"|"-a"|"-r"|"-v"|"-vv"|"-avv"|"-av"|"--all"|"--remotes"|"--show-current"|"--merged"|"--no-merged")),
            ["git", "status", args @ ..] => args.iter().all(|a| matches!(*a,"-s"|"-sb"|"-bs"|"-b"|"--short"|"--porcelain"|"--branch")),
            ["git", "log", args @ ..] => args.iter().all(|a| matches!(*a,"--oneline"|"-1"|"-3"|"-5"|"-10"|"-20"|"--decorate")) && args.iter().any(|a| a.starts_with('-') && !a.starts_with("--")),
            ["git", "rev-parse", "--abbrev-ref", "HEAD"] | ["git", "rev-parse", "--short", "HEAD"] | ["git", "rev-parse", "HEAD"] => true,
            ["pwd"] | ["ls"] | ["ls", "-l"|"-a"|"-la"|"-al"] => !git,
            _ => false,
        };
        if !allowed {return None;}
        parts.push(match words.as_slice() {
            ["git", "branch", "--list"] => "git branch".into(),
            ["git", "branch", "--all"] => "git branch -a".into(),
            ["git", "status", "--short"] => "git status -s".into(),
            ["git", "status", "-bs"] => "git status -sb".into(),
            _ => words.join(" "),
        });
    }
    Some(parts.join(" && "))
}

/// Only safe probes in one model batch share a snapshot. No replays across a
/// mutation, model round, process poll, error, cwd change or user turn.
pub(crate) fn snapshot_key(call: &Value) -> Option<String> {
    let input = &call["input"];
    let name = call["name"].as_str()?;
    match name {
        "bash" if input["background"] != true => probe(input["command"].as_str()?, false),
        "ls" | "find" | "grep" | "read" | "diff" => {
            let mut args = input.clone();
            args.sort_all_objects();
            Some(format!("{name}:{args}"))
        }
        _ => None,
    }
}

impl Scope {
    pub fn new(text: &str) -> Self {
        match lookup(text) {
            Some(git) => Self {git, end: Some(Instant::now()+Duration::from_secs(45)), used:false},
            None => Self::default(),
        }
    }
    pub fn quick(&self) -> bool {self.end.is_some()}
    pub fn expired(&self) -> bool { self.end.is_some_and(|t| Instant::now() >= t) }
    pub fn deadline(&self, parent: Option<Instant>) -> Option<Instant> {
        self.end.into_iter().chain(parent).min()
    }
    fn tool(&self, name:&str) -> bool {
        name == "bash" || (!self.git && matches!(name,"ls"|"find"|"process_list"))
    }
    pub fn request(&self, req: &mut Value) {
        if !self.quick() {return;}
        if let Some(tools) = req["tools"].as_array_mut() {
            tools.retain(|s| !self.used && self.tool(s["name"].as_str().unwrap_or("")));
        }
        req["maxTokens"] = json!(req["maxTokens"].as_u64().unwrap_or(1024).min(1024));
        let note = if self.used {"Answer now from the results. No more tools."} else {"One foreground inventory call only. For Git use plain git worktree list && git branch -a, git status -sb or git log -5 --oneline as needed. No cd, pipes or maintenance."};
        req["system"] = json!(format!("{}\n{note} Give just the requested facts, no preamble.",req["system"].as_str().unwrap_or("")));
    }
    pub fn admit(&mut self, call:&Value) -> bool {
        if !self.quick() {return true;}
        let name = call["name"].as_str().unwrap_or("");
        if self.used || self.expired() || !self.tool(name) || call["input"]["background"] == true {return false;}
        if name == "bash" && probe(call["input"]["command"].as_str().unwrap_or(""), self.git).is_none() {return false;}
        self.used = true;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fast_path_preserves_explicit_work() {
        for s in ["查看当前分支", "what worktree/branches do we have for this project?", "列出所有工作树和分支", "list files here"] {assert!(Scope::new(s).quick(),"{s}");}
        for s in ["list branches and push", "列出分支然后合并", "release", "查一下分支为什么测试失败", "implement branch list", "修复文件列表"] {assert!(!Scope::new(s).quick(),"{s}");}
    }
    #[test]
    fn positive_grammar_and_deadline() {
        let mut s = Scope::new("git status");
        let now = Instant::now();
        assert_eq!(s.deadline(Some(now)),Some(now));
        assert!(s.deadline(None).unwrap() <= now+Duration::from_secs(45));
        for cmd in ["git branch -D main", "git branch evil", "git status; git push", "git status\nrm -rf x", "git status $(x)", "git status >out", "cargo test", "git worktree add tmp"] {assert!(probe(cmd,true).is_none(),"{cmd}");}
        assert!(!s.admit(&json!({"name":"bash","input":{"command":"git status","background":true}})));
        assert!(s.admit(&json!({"name":"bash","input":{"command":"git status"}})));
        let mut req = json!({"tools":[{"name":"bash"}],"maxTokens":256});
        s.request(&mut req);
        assert_eq!(req["tools"],json!([]));
        assert_eq!(req["maxTokens"],256);
        s.end=Some(now);
        assert!(s.expired());
    }
}
