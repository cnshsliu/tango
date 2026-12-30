//! Manual subcommand parser for `tango-swarm-runtime`.
//!
//! The parser is intentionally dependency-free and strict: unknown commands,
//! unknown flags, flags not valid for a given subcommand, and missing values
//! are all usage errors (exit code 2 in `main`).

use std::path::PathBuf;

#[derive(Debug, PartialEq)]
pub enum Command {
    RemoteWorker {
        host: String,
        config: PathBuf,
        once: bool,
    },
    RemoteGateway {
        root: PathBuf,
        node: String,
    },
    Serve {
        root: Option<PathBuf>,
    },
    Connect {
        root: Option<PathBuf>,
    },
    Status {
        root: Option<PathBuf>,
        json: bool,
    },
    Stop {
        root: Option<PathBuf>,
        grace_ms: Option<u64>,
    },
    Doctor {
        root: Option<PathBuf>,
        json: bool,
    },
    BackupCreate {
        root: Option<PathBuf>,
    },
    BackupList {
        root: Option<PathBuf>,
        json: bool,
    },
    BackupVerify {
        root: Option<PathBuf>,
        backup_id: String,
    },
    RestoreShadow {
        root: Option<PathBuf>,
        backup_id: String,
        shadow: Option<PathBuf>,
    },
    RestoreActivate {
        root: Option<PathBuf>,
        shadow: String,
    },
    UpgradePrepare {
        root: Option<PathBuf>,
        target_version: String,
    },
    UpgradeRollback {
        root: Option<PathBuf>,
    },
    UpgradeStatus {
        root: Option<PathBuf>,
        json: bool,
    },
    SwarmCreate {
        launch: bool,
        root: Option<PathBuf>,
        goal: Option<String>,
        autonomy: Option<String>,
        budget_cny: Option<f64>,
        project_root: Option<String>,
        base_ref: Option<String>,
        template: Option<String>,
        file: Option<String>,
    },
    SwarmDefine {
        root: Option<PathBuf>,
        goal: Option<String>,
        autonomy: Option<String>,
        budget_cny: Option<f64>,
        project_root: Option<String>,
        base_ref: Option<String>,
        template: Option<String>,
        file: Option<String>,
    },
    SwarmWizard {
        root: Option<PathBuf>,
        goal: Option<String>,
        template: Option<String>,
        project_root: Option<String>,
        base_ref: Option<String>,
    },
    TemplateList {
        root: Option<PathBuf>,
        project: Option<String>,
        json: bool,
    },
    TemplateShow {
        root: Option<PathBuf>,
        template_id: String,
        project: Option<String>,
        json: bool,
    },
    Rpc {
        root: Option<PathBuf>,
        method: String,
        file: Option<String>,
    },
    SwarmList {
        root: Option<PathBuf>,
        json: bool,
    },
    SwarmStatus {
        root: Option<PathBuf>,
        swarm_id: String,
        json: bool,
    },
    SwarmPause {
        root: Option<PathBuf>,
        swarm_id: String,
        by: Option<String>,
        reason: Option<String>,
    },
    SwarmLaunch {
        root: Option<PathBuf>,
        swarm_id: String,
    },
    SwarmResume {
        root: Option<PathBuf>,
        swarm_id: String,
    },
    SwarmTasks {
        root: Option<PathBuf>,
        swarm_id: String,
        json: bool,
    },
    SwarmApprovals {
        root: Option<PathBuf>,
        swarm_id: String,
        json: bool,
    },
    SwarmDecide {
        root: Option<PathBuf>,
        approval_id: String,
        approved: bool,
        decided_by: String,
        reason: Option<String>,
    },
    SwarmEvents {
        root: Option<PathBuf>,
        swarm_id: String,
        after_seq: Option<u64>,
        limit: Option<usize>,
        json: bool,
    },
    SwarmMessages {
        root: Option<PathBuf>,
        swarm_id: String,
        json: bool,
    },
    SwarmPlan {
        root: Option<PathBuf>,
        swarm_id: String,
        file: Option<String>,
        mode: Option<String>,
    },
    SwarmTakeover {
        root: Option<PathBuf>,
        task_id: String,
        to_member_id: String,
        authorized_by: String,
    },
    SwarmSetGoal {
        root: Option<PathBuf>,
        swarm_id: String,
        goal: String,
        reason: Option<String>,
        changed_by: String,
    },
    SwarmGoalHistory {
        root: Option<PathBuf>,
        swarm_id: String,
        json: bool,
    },
    Tui {
        root: Option<PathBuf>,
        once: bool,
    },
    WorkerRun {
        root: Option<PathBuf>,
        swarm_id: String,
        member_id: String,
        command: String,
    },
    WorkerLoop {
        root: Option<PathBuf>,
        swarm_id: String,
        member_id: String,
        command: String,
    },
    WorkerAgent {
        root: Option<PathBuf>,
        swarm_id: String,
        member_id: String,
        program: String,
        model: Option<String>,
    },
    WorkerAgentLoop {
        root: Option<PathBuf>,
        swarm_id: String,
        member_id: String,
        program: String,
        model: Option<String>,
    },
    WorkerReview {
        root: Option<PathBuf>,
        swarm_id: String,
        member_id: String,
        command: String,
    },
    WorkerReviewLoop {
        root: Option<PathBuf>,
        swarm_id: String,
        member_id: String,
        command: String,
    },
    Help,
}

impl Command {
    /// Short name used in "not implemented" messages while commands are stubs.
    pub fn label(&self) -> &'static str {
        match self {
            Command::RemoteWorker { .. } => "remote-worker",
            Command::RemoteGateway { .. } => "remote-gateway",
            Command::Serve { .. } => "serve",
            Command::Connect { .. } => "connect",
            Command::Status { .. } => "status",
            Command::Stop { .. } => "stop",
            Command::Doctor { .. } => "doctor",
            Command::BackupCreate { .. } => "backup create",
            Command::BackupList { .. } => "backup list",
            Command::BackupVerify { .. } => "backup verify",
            Command::RestoreShadow { .. } => "restore --backup",
            Command::RestoreActivate { .. } => "restore --activate",
            Command::UpgradePrepare { .. } => "upgrade prepare",
            Command::UpgradeRollback { .. } => "upgrade rollback",
            Command::UpgradeStatus { .. } => "upgrade status",
            Command::SwarmCreate { .. } => "swarm create",
            Command::SwarmDefine { .. } => "swarm define",
            Command::SwarmWizard { .. } => "swarm wizard",
            Command::TemplateList { .. } => "template list",
            Command::TemplateShow { .. } => "template show",
            Command::Rpc { .. } => "rpc",
            Command::SwarmList { .. } => "swarm list",
            Command::SwarmStatus { .. } => "swarm status",
            Command::SwarmPause { .. } => "swarm pause",
            Command::SwarmResume { .. } => "swarm resume",
            Command::SwarmLaunch { .. } => "swarm launch",
            Command::SwarmTasks { .. } => "swarm tasks",
            Command::SwarmApprovals { .. } => "swarm approvals",
            Command::SwarmDecide { approved, .. } => {
                if *approved {
                    "swarm approve"
                } else {
                    "swarm deny"
                }
            }
            Command::SwarmEvents { .. } => "swarm events",
            Command::SwarmMessages { .. } => "swarm messages",
            Command::SwarmPlan { .. } => "swarm plan",
            Command::SwarmTakeover { .. } => "swarm takeover",
            Command::SwarmSetGoal { .. } => "swarm set-goal",
            Command::SwarmGoalHistory { .. } => "swarm goal-history",
            Command::Tui { .. } => "tui",
            Command::WorkerRun { .. } => "worker run",
            Command::WorkerLoop { .. } => "worker loop",
            Command::WorkerAgent { .. } => "worker agent",
            Command::WorkerAgentLoop { .. } => "worker agent-loop",
            Command::WorkerReview { .. } => "worker review",
            Command::WorkerReviewLoop { .. } => "worker review-loop",
            Command::Help => "help",
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum ParseOutcome {
    Run(Command),
    Help,
    UsageError(String),
}

pub fn help_text() -> &'static str {
    "\
tango-swarm-runtime - local Tango Swarm runtime

USAGE:
    tango-swarm-runtime serve    [--root <dir>]
    tango-swarm-runtime remote-gateway --root <dir> --node <identity>
    tango-swarm-runtime remote-worker --host <alias> --config <path> [--once]
    tango-swarm-runtime connect  [--root <dir>]
    tango-swarm-runtime status   [--root <dir>] [--json]
    tango-swarm-runtime stop     [--root <dir>] [--grace-ms N]
    tango-swarm-runtime doctor   [--root <dir>] [--json]
    tango-swarm-runtime backup create [--root <dir>]
    tango-swarm-runtime backup list   [--root <dir>] [--json]
    tango-swarm-runtime backup verify [--root <dir>] <backupId>
    tango-swarm-runtime restore [--root <dir>] --backup <backupId> [--shadow <dir>]
    tango-swarm-runtime restore [--root <dir>] --shadow <shadowId> --activate
    tango-swarm-runtime upgrade prepare [--root <dir>] --to-version <v>
    tango-swarm-runtime upgrade rollback [--root <dir>]
    tango-swarm-runtime upgrade status [--root <dir>] [--json]
    tango-swarm-runtime swarm create --goal <text> [--autonomy <mode>] [--budget <cny>] [--launch]
                                     [--project <dir>] [--base-ref <ref>] [--template <id|auto>]
                                     [--file <json|->] [--root <dir>]
    tango-swarm-runtime swarm define --goal <text> [--template <id|auto>] [--project <dir>]
                                     [--base-ref <ref>] [--autonomy <mode>] [--budget <cny>]
                                     [--file <json|->] [--root <dir>]
    tango-swarm-runtime swarm wizard [--goal <text>] [--template <id|auto>] [--project <dir>]
                                     [--base-ref <ref>] [--root <dir>]
    tango-swarm-runtime template list [--project <dir>] [--json] [--root <dir>]
    tango-swarm-runtime template show <templateId> [--project <dir>] [--json] [--root <dir>]
    tango-swarm-runtime rpc <method> [--file <json|->] [--root <dir>]
    tango-swarm-runtime swarm list [--json] [--root <dir>]
    tango-swarm-runtime swarm status <swarmId> [--json] [--root <dir>]
    tango-swarm-runtime swarm pause <swarmId> [--by <name>] [--reason <text>] [--root <dir>]
    tango-swarm-runtime swarm resume <swarmId> [--root <dir>]
    tango-swarm-runtime swarm launch <swarmId> [--root <dir>]
    tango-swarm-runtime swarm tasks <swarmId> [--json] [--root <dir>]
    tango-swarm-runtime swarm approvals <swarmId> [--json] [--root <dir>]
    tango-swarm-runtime swarm approve <approvalId> [--by <name>] [--reason <text>] [--root <dir>]
    tango-swarm-runtime swarm deny <approvalId> [--by <name>] [--reason <text>] [--root <dir>]
    tango-swarm-runtime swarm events <swarmId> [--after <seq>] [--limit <n>] [--json] [--root <dir>]
    tango-swarm-runtime swarm messages <swarmId> [--json] [--root <dir>]
    tango-swarm-runtime swarm plan <swarmId> [--file <path|-> | --mode software|research] [--root <dir>]
    tango-swarm-runtime swarm takeover <taskId> --to <memberId> [--by <name>] [--root <dir>]
    tango-swarm-runtime swarm set-goal <swarmId> --goal <text> [--reason <text>] [--by <name>] [--root <dir>]
    tango-swarm-runtime swarm goal-history <swarmId> [--json] [--root <dir>]
    tango-swarm-runtime tui [--once] [--root <dir>]
    tango-swarm-runtime worker run --swarm <id> --member <id> --command <cmd> [--root <dir>]
    tango-swarm-runtime worker loop --swarm <id> --member <id> --command <cmd> [--root <dir>]
    tango-swarm-runtime worker review --swarm <id> --member <id> --command <cmd> [--root <dir>]
    tango-swarm-runtime worker review-loop --swarm <id> --member <id> --command <cmd> [--root <dir>]
    tango-swarm-runtime worker agent --swarm <id> --member <id> [--program <tango>] [--model <m>] [--root <dir>]
    tango-swarm-runtime worker agent-loop --swarm <id> --member <id> [--program <tango>] [--model <m>] [--root <dir>]
    tango-swarm-runtime help

ENVIRONMENT:
    TANGO_SWARM_HOME    Runtime root override (after --root, before <tango home>/swarm)
    TANGO_HOME          Tango home directory (default: ~/.tango)

EXIT CODES:
    0   success
    1   general error
    2   usage error
    3   runtime unavailable / failed to connect or start
    4   verification failed / corrupt data
    75  upgrade prepared, restart permitted
"
}

#[derive(Default, Debug)]
struct Opts {
    root: Option<PathBuf>,
    json: bool,
    grace_ms: Option<u64>,
    backup: Option<String>,
    shadow: Option<String>,
    activate: bool,
    to_version: Option<String>,
    goal: Option<String>,
    autonomy: Option<String>,
    budget_cny: Option<f64>,
    project: Option<String>,
    base_ref: Option<String>,
    swarm: Option<String>,
    member: Option<String>,
    command: Option<String>,
    program: Option<String>,
    model: Option<String>,
    file: Option<String>,
    mode: Option<String>,
    template: Option<String>,
    to: Option<String>,
    once: bool,
    launch: bool,
    by: Option<String>,
    reason: Option<String>,
    after: Option<u64>,
    limit: Option<usize>,
    positionals: Vec<String>,
}

fn take_value(
    tokens: &[String],
    i: &mut usize,
    inline: Option<String>,
    name: &str,
) -> Result<String, String> {
    let v = match inline {
        Some(v) => v,
        None => {
            if *i + 1 >= tokens.len() {
                return Err(format!("missing value for {name}"));
            }
            let next = &tokens[*i + 1];
            if next.starts_with('-') && next.len() > 1 {
                return Err(format!("missing value for {name}"));
            }
            *i += 1;
            tokens[*i].clone()
        }
    };
    if v.is_empty() {
        return Err(format!("empty value for {name}"));
    }
    Ok(v)
}

fn scan(tokens: &[String]) -> Result<Opts, String> {
    let mut o = Opts::default();
    let mut i = 0usize;
    while i < tokens.len() {
        let tok = tokens[i].as_str();
        let (name, inline) = match tok.split_once('=') {
            Some((n, v)) if n.starts_with("--") => (n, Some(v.to_string())),
            _ => (tok, None),
        };
        match name {
            "--launch" if inline.is_none() => o.launch = true,
            "--root" => {
                o.root = Some(PathBuf::from(take_value(tokens, &mut i, inline, "--root")?));
            }
            "--grace-ms" => {
                let v = take_value(tokens, &mut i, inline, "--grace-ms")?;
                let n = v
                    .parse::<u64>()
                    .map_err(|_| format!("--grace-ms expects a non-negative integer, got {v:?}"))?;
                o.grace_ms = Some(n);
            }
            "--backup" => {
                o.backup = Some(take_value(tokens, &mut i, inline, "--backup")?);
            }
            "--shadow" => {
                o.shadow = Some(take_value(tokens, &mut i, inline, "--shadow")?);
            }
            "--to-version" => {
                o.to_version = Some(take_value(tokens, &mut i, inline, "--to-version")?);
            }
            "--goal" => {
                o.goal = Some(take_value(tokens, &mut i, inline, "--goal")?);
            }
            "--autonomy" => {
                o.autonomy = Some(take_value(tokens, &mut i, inline, "--autonomy")?);
            }
            "--budget" => {
                let v = take_value(tokens, &mut i, inline, "--budget")?;
                let n = v
                    .parse::<f64>()
                    .map_err(|_| format!("--budget expects a non-negative number, got {v:?}"))?;
                if !n.is_finite() || n < 0.0 {
                    return Err(format!("--budget expects a non-negative number, got {v:?}"));
                }
                o.budget_cny = Some(n);
            }
            "--project" => {
                o.project = Some(take_value(tokens, &mut i, inline, "--project")?);
            }
            "--base-ref" => {
                o.base_ref = Some(take_value(tokens, &mut i, inline, "--base-ref")?);
            }
            "--swarm" => {
                o.swarm = Some(take_value(tokens, &mut i, inline, "--swarm")?);
            }
            "--member" => {
                o.member = Some(take_value(tokens, &mut i, inline, "--member")?);
            }
            "--command" => {
                o.command = Some(take_value(tokens, &mut i, inline, "--command")?);
            }
            "--program" => {
                o.program = Some(take_value(tokens, &mut i, inline, "--program")?);
            }
            "--model" => {
                o.model = Some(take_value(tokens, &mut i, inline, "--model")?);
            }
            "--file" => {
                o.file = Some(take_value(tokens, &mut i, inline, "--file")?);
            }
            "--mode" => {
                o.mode = Some(take_value(tokens, &mut i, inline, "--mode")?);
            }
            "--template" => {
                o.template = Some(take_value(tokens, &mut i, inline, "--template")?);
            }
            "--to" => {
                o.to = Some(take_value(tokens, &mut i, inline, "--to")?);
            }
            "--by" => {
                o.by = Some(take_value(tokens, &mut i, inline, "--by")?);
            }
            "--reason" => {
                o.reason = Some(take_value(tokens, &mut i, inline, "--reason")?);
            }
            "--after" => {
                let v = take_value(tokens, &mut i, inline, "--after")?;
                o.after =
                    Some(v.parse::<u64>().map_err(|_| {
                        format!("--after expects a non-negative integer, got {v:?}")
                    })?);
            }
            "--limit" => {
                let v = take_value(tokens, &mut i, inline, "--limit")?;
                let n = v
                    .parse::<usize>()
                    .map_err(|_| format!("--limit expects a positive integer, got {v:?}"))?;
                if n == 0 {
                    return Err("--limit expects a positive integer, got 0".into());
                }
                o.limit = Some(n);
            }
            "--once" => {
                if inline.is_some() {
                    return Err("--once takes no value".into());
                }
                o.once = true;
            }
            "--json" => {
                if inline.is_some() {
                    return Err("--json takes no value".into());
                }
                o.json = true;
            }
            "--activate" => {
                if inline.is_some() {
                    return Err("--activate takes no value".into());
                }
                o.activate = true;
            }
            _ if tok.starts_with('-') => return Err(format!("unknown option {tok:?}")),
            _ => o.positionals.push(tokens[i].clone()),
        }
        i += 1;
    }
    Ok(o)
}

fn reject_unlisted_flags(o: &Opts, allowed: &[&str]) -> Result<(), String> {
    let present = [
        ("--launch", o.launch),
        ("--json", o.json),
        ("--grace-ms", o.grace_ms.is_some()),
        ("--backup", o.backup.is_some()),
        ("--shadow", o.shadow.is_some()),
        ("--activate", o.activate),
        ("--to-version", o.to_version.is_some()),
        ("--goal", o.goal.is_some()),
        ("--autonomy", o.autonomy.is_some()),
        ("--budget", o.budget_cny.is_some()),
        ("--project", o.project.is_some()),
        ("--base-ref", o.base_ref.is_some()),
        ("--swarm", o.swarm.is_some()),
        ("--member", o.member.is_some()),
        ("--command", o.command.is_some()),
        ("--program", o.program.is_some()),
        ("--model", o.model.is_some()),
        ("--file", o.file.is_some()),
        ("--mode", o.mode.is_some()),
        ("--template", o.template.is_some()),
        ("--to", o.to.is_some()),
        ("--once", o.once),
        ("--by", o.by.is_some()),
        ("--reason", o.reason.is_some()),
        ("--after", o.after.is_some()),
        ("--limit", o.limit.is_some()),
    ];
    for (name, on) in present {
        if on && !allowed.contains(&name) {
            return Err(format!("option {name} is not valid here"));
        }
    }
    Ok(())
}

fn no_positionals(o: &Opts) -> Result<(), String> {
    match o.positionals.first() {
        Some(p) => Err(format!("unexpected argument {p:?}")),
        None => Ok(()),
    }
}

fn parse_simple(args: &[String], allowed: &[&str]) -> Result<Opts, String> {
    let o = scan(args)?;
    reject_unlisted_flags(&o, allowed)?;
    no_positionals(&o)?;
    Ok(o)
}

pub fn parse(args: &[String]) -> ParseOutcome {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        return ParseOutcome::Help;
    }
    let Some(cmd) = args.first() else {
        return ParseOutcome::Help;
    };
    match cmd.as_str() {
        "remote-worker" => {
            let mut host = None;
            let mut config = None;
            let mut once = false;
            let mut args = args[1..].iter();
            while let Some(flag) = args.next() {
                match flag.as_str() {
                    "--host" if host.is_none() => host = args.next().cloned(),
                    "--config" if config.is_none() => config = args.next().map(PathBuf::from),
                    "--once" if !once => once = true,
                    _ => {
                        return ParseOutcome::UsageError(
                            "remote-worker requires --host <alias> --config <path> [--once]".into(),
                        )
                    }
                }
            }
            match (host, config) {
                (Some(host), Some(config)) if !host.trim().is_empty() => {
                    ParseOutcome::Run(Command::RemoteWorker { host, config, once })
                }
                _ => ParseOutcome::UsageError(
                    "remote-worker requires --host <alias> --config <path> [--once]".into(),
                ),
            }
        }
        "remote-gateway" => {
            let mut root = None;
            let mut node = None;
            let mut args = args[1..].iter();
            while let Some(flag) = args.next() {
                match flag.as_str() {
                    "--root" if root.is_none() => root = args.next().map(PathBuf::from),
                    "--node" if node.is_none() => node = args.next().cloned(),
                    _ => {
                        return ParseOutcome::UsageError(
                            "remote-gateway requires only --root <dir> and --node <identity>"
                                .into(),
                        )
                    }
                }
            }
            match (root, node) {
                (Some(root), Some(node)) if !node.trim().is_empty() => {
                    ParseOutcome::Run(Command::RemoteGateway { root, node })
                }
                _ => ParseOutcome::UsageError(
                    "remote-gateway requires --root <dir> --node <identity>".into(),
                ),
            }
        }
        "help" => ParseOutcome::Help,
        "serve" => match parse_simple(&args[1..], &[]) {
            Ok(o) => ParseOutcome::Run(Command::Serve { root: o.root }),
            Err(e) => ParseOutcome::UsageError(e),
        },
        "connect" => match parse_simple(&args[1..], &[]) {
            Ok(o) => ParseOutcome::Run(Command::Connect { root: o.root }),
            Err(e) => ParseOutcome::UsageError(e),
        },
        "status" => match parse_simple(&args[1..], &["--json"]) {
            Ok(o) => ParseOutcome::Run(Command::Status {
                root: o.root,
                json: o.json,
            }),
            Err(e) => ParseOutcome::UsageError(e),
        },
        "stop" => match parse_simple(&args[1..], &["--grace-ms"]) {
            Ok(o) => ParseOutcome::Run(Command::Stop {
                root: o.root,
                grace_ms: o.grace_ms,
            }),
            Err(e) => ParseOutcome::UsageError(e),
        },
        "doctor" => match parse_simple(&args[1..], &["--json"]) {
            Ok(o) => ParseOutcome::Run(Command::Doctor {
                root: o.root,
                json: o.json,
            }),
            Err(e) => ParseOutcome::UsageError(e),
        },
        "backup" => parse_backup(&args[1..]),
        "restore" => parse_restore(&args[1..]),
        "upgrade" => parse_upgrade(&args[1..]),
        "swarm" => parse_swarm(&args[1..]),
        "template" => parse_template(&args[1..]),
        "rpc" => parse_rpc(&args[1..]),
        "worker" => parse_worker(&args[1..]),
        "tui" => match parse_simple(&args[1..], &["--once"]) {
            Ok(o) => ParseOutcome::Run(Command::Tui {
                root: o.root,
                once: o.once,
            }),
            Err(e) => ParseOutcome::UsageError(e),
        },
        other => ParseOutcome::UsageError(format!("unknown command {other:?}")),
    }
}

fn parse_backup(args: &[String]) -> ParseOutcome {
    let Some(sub) = args.first() else {
        return ParseOutcome::UsageError(
            "backup requires a subcommand: create | list | verify".into(),
        );
    };
    let rest = &args[1..];
    match sub.as_str() {
        "create" => match parse_simple(rest, &[]) {
            Ok(o) => ParseOutcome::Run(Command::BackupCreate { root: o.root }),
            Err(e) => ParseOutcome::UsageError(e),
        },
        "list" => match parse_simple(rest, &["--json"]) {
            Ok(o) => ParseOutcome::Run(Command::BackupList {
                root: o.root,
                json: o.json,
            }),
            Err(e) => ParseOutcome::UsageError(e),
        },
        "verify" => {
            let o = match scan(rest) {
                Ok(o) => o,
                Err(e) => return ParseOutcome::UsageError(e),
            };
            if let Err(e) = reject_unlisted_flags(&o, &[]) {
                return ParseOutcome::UsageError(e);
            }
            match o.positionals.as_slice() {
                [backup_id] => ParseOutcome::Run(Command::BackupVerify {
                    root: o.root,
                    backup_id: backup_id.clone(),
                }),
                [] => ParseOutcome::UsageError("backup verify requires <backupId>".into()),
                _ => ParseOutcome::UsageError("backup verify accepts only one <backupId>".into()),
            }
        }
        other => ParseOutcome::UsageError(format!(
            "unknown backup subcommand {other:?} (expected create, list, or verify)"
        )),
    }
}

fn parse_restore(args: &[String]) -> ParseOutcome {
    let o = match scan(args) {
        Ok(o) => o,
        Err(e) => return ParseOutcome::UsageError(e),
    };
    if let Err(e) = reject_unlisted_flags(&o, &["--backup", "--shadow", "--activate"]) {
        return ParseOutcome::UsageError(e);
    }
    if let Some(p) = o.positionals.first() {
        return ParseOutcome::UsageError(format!("unexpected argument {p:?}"));
    }
    match (o.backup, o.shadow, o.activate) {
        (Some(backup_id), shadow, false) => ParseOutcome::Run(Command::RestoreShadow {
            root: o.root,
            backup_id,
            shadow: shadow.map(PathBuf::from),
        }),
        (None, Some(shadow), true) => ParseOutcome::Run(Command::RestoreActivate {
            root: o.root,
            shadow,
        }),
        (Some(_), _, true) => ParseOutcome::UsageError(
            "restore --backup cannot be combined with --activate; prepare and activate separately"
                .into(),
        ),
        _ => ParseOutcome::UsageError(
            "restore requires --backup <backupId> [--shadow <dir>] or --shadow <shadowId> --activate"
                .into(),
        ),
    }
}

fn parse_upgrade(args: &[String]) -> ParseOutcome {
    let Some(sub) = args.first() else {
        return ParseOutcome::UsageError(
            "upgrade requires a subcommand: prepare | rollback | status".into(),
        );
    };
    let rest = &args[1..];
    match sub.as_str() {
        "prepare" => {
            let o = match parse_simple(rest, &["--to-version"]) {
                Ok(o) => o,
                Err(e) => return ParseOutcome::UsageError(e),
            };
            match o.to_version {
                Some(target_version) => ParseOutcome::Run(Command::UpgradePrepare {
                    root: o.root,
                    target_version,
                }),
                None => {
                    ParseOutcome::UsageError("upgrade prepare requires --to-version <v>".into())
                }
            }
        }
        "rollback" => match parse_simple(rest, &[]) {
            Ok(o) => ParseOutcome::Run(Command::UpgradeRollback { root: o.root }),
            Err(e) => ParseOutcome::UsageError(e),
        },
        "status" => match parse_simple(rest, &["--json"]) {
            Ok(o) => ParseOutcome::Run(Command::UpgradeStatus {
                root: o.root,
                json: o.json,
            }),
            Err(e) => ParseOutcome::UsageError(e),
        },
        other => ParseOutcome::UsageError(format!(
            "unknown upgrade subcommand {other:?} (expected prepare, rollback, or status)"
        )),
    }
}

fn parse_swarm(args: &[String]) -> ParseOutcome {
    let Some(sub) = args.first() else {
        return ParseOutcome::UsageError(
            "swarm requires a subcommand: create | list | status | pause | resume | tasks".into(),
        );
    };
    let rest = &args[1..];
    match sub.as_str() {
        "create" => {
            let o = match parse_simple(
                rest,
                &[
                    "--launch",
                    "--goal",
                    "--autonomy",
                    "--budget",
                    "--project",
                    "--base-ref",
                    "--template",
                    "--file",
                ],
            ) {
                Ok(o) => o,
                Err(e) => return ParseOutcome::UsageError(e),
            };
            if o.goal.is_none() && o.file.is_none() {
                return ParseOutcome::UsageError(
                    "swarm create requires --goal <text> or --file <json|->".into(),
                );
            }
            ParseOutcome::Run(Command::SwarmCreate {
                launch: o.launch,
                root: o.root,
                goal: o.goal,
                autonomy: o.autonomy,
                budget_cny: o.budget_cny,
                project_root: o.project,
                base_ref: o.base_ref,
                template: o.template,
                file: o.file,
            })
        }
        "define" => {
            let o = match parse_simple(
                rest,
                &[
                    "--goal",
                    "--autonomy",
                    "--budget",
                    "--project",
                    "--base-ref",
                    "--template",
                    "--file",
                ],
            ) {
                Ok(o) => o,
                Err(e) => return ParseOutcome::UsageError(e),
            };
            if o.goal.is_none() && o.file.is_none() {
                return ParseOutcome::UsageError(
                    "swarm define requires --goal <text> or --file <json|->".into(),
                );
            }
            ParseOutcome::Run(Command::SwarmDefine {
                root: o.root,
                goal: o.goal,
                autonomy: o.autonomy,
                budget_cny: o.budget_cny,
                project_root: o.project,
                base_ref: o.base_ref,
                template: o.template,
                file: o.file,
            })
        }
        "wizard" => {
            let o = match parse_simple(
                rest,
                &["--goal", "--project", "--base-ref", "--template"],
            ) {
                Ok(o) => o,
                Err(e) => return ParseOutcome::UsageError(e),
            };
            ParseOutcome::Run(Command::SwarmWizard {
                root: o.root,
                goal: o.goal,
                template: o.template,
                project_root: o.project,
                base_ref: o.base_ref,
            })
        }
        "list" => match parse_simple(rest, &["--json"]) {
            Ok(o) => ParseOutcome::Run(Command::SwarmList {
                root: o.root,
                json: o.json,
            }),
            Err(e) => ParseOutcome::UsageError(e),
        },
        "status" => {
            let o = match scan(rest) {
                Ok(o) => o,
                Err(e) => return ParseOutcome::UsageError(e),
            };
            if let Err(e) = reject_unlisted_flags(&o, &["--json"]) {
                return ParseOutcome::UsageError(e);
            }
            match o.positionals.as_slice() {
                [swarm_id] => ParseOutcome::Run(Command::SwarmStatus {
                    root: o.root,
                    swarm_id: swarm_id.clone(),
                    json: o.json,
                }),
                [] => ParseOutcome::UsageError("swarm status requires <swarmId>".into()),
                _ => ParseOutcome::UsageError("swarm status accepts only one <swarmId>".into()),
            }
        }
        "pause" | "resume" | "launch" => {
            let o = match scan(rest) {
                Ok(o) => o,
                Err(e) => return ParseOutcome::UsageError(e),
            };
            let allowed: &[&str] = if sub == "pause" { &["--by", "--reason"] } else { &[] };
            if let Err(e) = reject_unlisted_flags(&o, allowed) {
                return ParseOutcome::UsageError(e);
            }
            match o.positionals.as_slice() {
                [swarm_id] => ParseOutcome::Run(if sub == "pause" {
                    Command::SwarmPause {
                        root: o.root,
                        swarm_id: swarm_id.clone(),
                        by: o.by,
                        reason: o.reason,
                    }
                } else if sub == "launch" {
                    Command::SwarmLaunch { root: o.root, swarm_id: swarm_id.clone() }
                } else {
                    Command::SwarmResume {
                        root: o.root,
                        swarm_id: swarm_id.clone(),
                    }
                }),
                _ => ParseOutcome::UsageError(format!(
                    "swarm {sub} requires exactly one <swarmId>"
                )),
            }
        }
        "tasks" => {
            let o = match scan(rest) {
                Ok(o) => o,
                Err(e) => return ParseOutcome::UsageError(e),
            };
            if let Err(e) = reject_unlisted_flags(&o, &["--json"]) {
                return ParseOutcome::UsageError(e);
            }
            match o.positionals.as_slice() {
                [swarm_id] => ParseOutcome::Run(Command::SwarmTasks {
                    root: o.root,
                    swarm_id: swarm_id.clone(),
                    json: o.json,
                }),
                _ => ParseOutcome::UsageError("swarm tasks requires <swarmId>".into()),
            }
        }
        "approvals" => {
            let o = match scan(rest) {
                Ok(o) => o,
                Err(e) => return ParseOutcome::UsageError(e),
            };
            if let Err(e) = reject_unlisted_flags(&o, &["--json"]) {
                return ParseOutcome::UsageError(e);
            }
            match o.positionals.as_slice() {
                [swarm_id] => ParseOutcome::Run(Command::SwarmApprovals {
                    root: o.root,
                    swarm_id: swarm_id.clone(),
                    json: o.json,
                }),
                _ => ParseOutcome::UsageError("swarm approvals requires <swarmId>".into()),
            }
        }
        "approve" | "deny" => {
            let o = match scan(rest) {
                Ok(o) => o,
                Err(e) => return ParseOutcome::UsageError(e),
            };
            if let Err(e) = reject_unlisted_flags(&o, &["--by", "--reason"]) {
                return ParseOutcome::UsageError(e);
            }
            match o.positionals.as_slice() {
                [approval_id] => ParseOutcome::Run(Command::SwarmDecide {
                    root: o.root,
                    approval_id: approval_id.clone(),
                    approved: sub == "approve",
                    decided_by: o.by.unwrap_or_else(|| "cli-user".into()),
                    reason: o.reason,
                }),
                _ => ParseOutcome::UsageError(format!(
                    "swarm {sub} requires exactly one <approvalId>"
                )),
            }
        }
        "events" => {
            let o = match scan(rest) {
                Ok(o) => o,
                Err(e) => return ParseOutcome::UsageError(e),
            };
            if let Err(e) = reject_unlisted_flags(&o, &["--json", "--after", "--limit"]) {
                return ParseOutcome::UsageError(e);
            }
            match o.positionals.as_slice() {
                [swarm_id] => ParseOutcome::Run(Command::SwarmEvents {
                    root: o.root,
                    swarm_id: swarm_id.clone(),
                    after_seq: o.after,
                    limit: o.limit,
                    json: o.json,
                }),
                _ => ParseOutcome::UsageError("swarm events requires <swarmId>".into()),
            }
        }
        "messages" => {
            let o = match scan(rest) {
                Ok(o) => o,
                Err(e) => return ParseOutcome::UsageError(e),
            };
            if let Err(e) = reject_unlisted_flags(&o, &["--json"]) {
                return ParseOutcome::UsageError(e);
            }
            match o.positionals.as_slice() {
                [swarm_id] => ParseOutcome::Run(Command::SwarmMessages {
                    root: o.root,
                    swarm_id: swarm_id.clone(),
                    json: o.json,
                }),
                _ => ParseOutcome::UsageError("swarm messages requires <swarmId>".into()),
            }
        }
        "plan" => {
            let o = match scan(rest) {
                Ok(o) => o,
                Err(e) => return ParseOutcome::UsageError(e),
            };
            if let Err(e) = reject_unlisted_flags(&o, &["--file", "--mode"]) {
                return ParseOutcome::UsageError(e);
            }
            match o.positionals.as_slice() {
                [swarm_id] => ParseOutcome::Run(Command::SwarmPlan {
                    root: o.root,
                    swarm_id: swarm_id.clone(),
                    file: o.file,
                    mode: o.mode,
                }),
                _ => ParseOutcome::UsageError("swarm plan requires <swarmId>".into()),
            }
        }
        "takeover" => {
            let o = match scan(rest) {
                Ok(o) => o,
                Err(e) => return ParseOutcome::UsageError(e),
            };
            if let Err(e) = reject_unlisted_flags(&o, &["--to", "--by"]) {
                return ParseOutcome::UsageError(e);
            }
            match (o.positionals.as_slice(), o.to) {
                ([task_id], Some(to_member_id)) => ParseOutcome::Run(Command::SwarmTakeover {
                    root: o.root,
                    task_id: task_id.clone(),
                    to_member_id,
                    authorized_by: o.by.unwrap_or_else(|| "cli-user".into()),
                }),
                ([], _) => ParseOutcome::UsageError("swarm takeover requires <taskId>".into()),
                (_, None) => ParseOutcome::UsageError("swarm takeover requires --to <memberId>".into()),
                _ => ParseOutcome::UsageError(
                    "swarm takeover accepts exactly one <taskId>".into(),
                ),
            }
        }
        "set-goal" => {
            let o = match scan(rest) {
                Ok(o) => o,
                Err(e) => return ParseOutcome::UsageError(e),
            };
            if let Err(e) = reject_unlisted_flags(&o, &["--goal", "--reason", "--by"]) {
                return ParseOutcome::UsageError(e);
            }
            match (o.positionals.as_slice(), o.goal) {
                ([swarm_id], Some(goal)) => ParseOutcome::Run(Command::SwarmSetGoal {
                    root: o.root,
                    swarm_id: swarm_id.clone(),
                    goal,
                    reason: o.reason,
                    changed_by: o.by.unwrap_or_else(|| "cli-user".into()),
                }),
                ([], _) => ParseOutcome::UsageError("swarm set-goal requires <swarmId>".into()),
                (_, None) => ParseOutcome::UsageError("swarm set-goal requires --goal <text>".into()),
                _ => ParseOutcome::UsageError(
                    "swarm set-goal accepts exactly one <swarmId>".into(),
                ),
            }
        }
        "goal-history" => {
            let o = match scan(rest) {
                Ok(o) => o,
                Err(e) => return ParseOutcome::UsageError(e),
            };
            if let Err(e) = reject_unlisted_flags(&o, &["--json"]) {
                return ParseOutcome::UsageError(e);
            }
            match o.positionals.as_slice() {
                [swarm_id] => ParseOutcome::Run(Command::SwarmGoalHistory {
                    root: o.root,
                    swarm_id: swarm_id.clone(),
                    json: o.json,
                }),
                _ => ParseOutcome::UsageError("swarm goal-history requires <swarmId>".into()),
            }
        }
        other => ParseOutcome::UsageError(format!(
            "unknown swarm subcommand {other:?} (expected create, list, status, pause, resume, tasks, approvals, approve, deny, events, messages, plan, takeover, set-goal, or goal-history)"
        )),
    }
}

fn parse_template(args: &[String]) -> ParseOutcome {
    let Some(sub) = args.first() else {
        return ParseOutcome::UsageError("template requires a subcommand: list | show".into());
    };
    let rest = &args[1..];
    match sub.as_str() {
        "list" => match parse_simple(rest, &["--json", "--project"]) {
            Ok(o) => ParseOutcome::Run(Command::TemplateList {
                root: o.root,
                project: o.project,
                json: o.json,
            }),
            Err(e) => ParseOutcome::UsageError(e),
        },
        "show" => {
            let o = match scan(rest) {
                Ok(o) => o,
                Err(e) => return ParseOutcome::UsageError(e),
            };
            if let Err(e) = reject_unlisted_flags(&o, &["--json", "--project"]) {
                return ParseOutcome::UsageError(e);
            }
            match o.positionals.as_slice() {
                [template_id] => ParseOutcome::Run(Command::TemplateShow {
                    root: o.root,
                    template_id: template_id.clone(),
                    project: o.project,
                    json: o.json,
                }),
                [] => ParseOutcome::UsageError("template show requires <templateId>".into()),
                _ => ParseOutcome::UsageError("template show accepts only one <templateId>".into()),
            }
        }
        other => ParseOutcome::UsageError(format!(
            "unknown template subcommand {other:?} (expected list or show)"
        )),
    }
}

fn parse_rpc(args: &[String]) -> ParseOutcome {
    let o = match scan(args) {
        Ok(o) => o,
        Err(e) => return ParseOutcome::UsageError(e),
    };
    if let Err(e) = reject_unlisted_flags(&o, &["--file"]) {
        return ParseOutcome::UsageError(e);
    }
    match o.positionals.as_slice() {
        [method] if !method.is_empty() => ParseOutcome::Run(Command::Rpc {
            root: o.root,
            method: method.clone(),
            file: o.file,
        }),
        [] => ParseOutcome::UsageError("rpc requires <method>".into()),
        _ => ParseOutcome::UsageError("rpc accepts exactly one <method>".into()),
    }
}

fn parse_worker(args: &[String]) -> ParseOutcome {
    let Some(sub) = args.first() else {
        return ParseOutcome::UsageError("worker requires a subcommand: run | loop".into());
    };
    let rest = &args[1..];
    match sub.as_str() {
        "run" | "loop" | "review" | "review-loop" => {
            let o = match parse_simple(rest, &["--swarm", "--member", "--command"]) {
                Ok(o) => o,
                Err(e) => return ParseOutcome::UsageError(e),
            };
            match (o.swarm, o.member, o.command) {
                (Some(swarm_id), Some(member_id), Some(command)) => {
                    ParseOutcome::Run(match sub.as_str() {
                        "run" => Command::WorkerRun {
                            root: o.root,
                            swarm_id,
                            member_id,
                            command,
                        },
                        "loop" => Command::WorkerLoop {
                            root: o.root,
                            swarm_id,
                            member_id,
                            command,
                        },
                        "review" => Command::WorkerReview {
                            root: o.root,
                            swarm_id,
                            member_id,
                            command,
                        },
                        _ => Command::WorkerReviewLoop {
                            root: o.root,
                            swarm_id,
                            member_id,
                            command,
                        },
                    })
                }
                _ => ParseOutcome::UsageError(format!(
                    "worker {sub} requires --swarm <id> --member <id> --command <cmd>"
                )),
            }
        }
        "agent" | "agent-loop" => {
            let o = match parse_simple(rest, &["--swarm", "--member", "--program", "--model"]) {
                Ok(o) => o,
                Err(e) => return ParseOutcome::UsageError(e),
            };
            match (o.swarm, o.member) {
                (Some(swarm_id), Some(member_id)) => {
                    let program = o.program.unwrap_or_else(|| "tango".into());
                    if sub == "agent" {
                        ParseOutcome::Run(Command::WorkerAgent {
                            root: o.root,
                            swarm_id,
                            member_id,
                            program,
                            model: o.model,
                        })
                    } else {
                        ParseOutcome::Run(Command::WorkerAgentLoop {
                            root: o.root,
                            swarm_id,
                            member_id,
                            program,
                            model: o.model,
                        })
                    }
                }
                _ => ParseOutcome::UsageError(
                    "worker agent requires --swarm <id> --member <id>".into(),
                ),
            }
        }
        other => ParseOutcome::UsageError(format!(
            "unknown worker subcommand {other:?} (expected run, loop, review, review-loop, agent, or agent-loop)"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_ok(args: &[&str]) -> Command {
        match parse(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>()) {
            ParseOutcome::Run(c) => c,
            other => panic!("expected Run, got {other:?}"),
        }
    }

    fn parse_err(args: &[&str]) -> String {
        match parse(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>()) {
            ParseOutcome::UsageError(e) => e,
            other => panic!("expected UsageError, got {other:?}"),
        }
    }

    #[test]
    fn remote_worker_requires_host_and_config_only() {
        assert_eq!(
            parse_ok(&[
                "remote-worker",
                "--host",
                "runtime",
                "--config",
                "worker.json",
                "--once"
            ])
            .label(),
            "remote-worker"
        );
        for bad in [
            vec!["remote-worker"],
            vec!["remote-worker", "--host", "runtime"],
            vec![
                "remote-worker",
                "--host",
                "runtime",
                "--config",
                "worker.json",
                "--root",
                "db",
            ],
        ] {
            assert!(!parse_err(&bad).is_empty());
        }
    }

    #[test]
    fn gateway_requires_a_pinned_node_and_explicit_root() {
        assert_eq!(
            parse_ok(&["remote-gateway", "--root", "/srv/swarm", "--node", "alpha"]).label(),
            "remote-gateway"
        );
        for bad in [
            vec!["remote-gateway"],
            vec!["remote-gateway", "--node", "alpha"],
            vec![
                "remote-gateway",
                "--root",
                "/srv/swarm",
                "--node",
                "alpha",
                "--command",
                "other",
            ],
        ] {
            assert!(!parse_err(&bad).is_empty());
        }
    }

    #[test]
    fn parses_every_spec_subcommand() {
        assert_eq!(parse_ok(&["serve"]), Command::Serve { root: None });
        assert_eq!(
            parse_ok(&["connect", "--root", "/r"]),
            Command::Connect {
                root: Some(PathBuf::from("/r"))
            }
        );
        assert_eq!(
            parse_ok(&["status", "--json", "--root", "/r"]),
            Command::Status {
                root: Some(PathBuf::from("/r")),
                json: true
            }
        );
        assert_eq!(
            parse_ok(&["stop", "--grace-ms", "1500", "--root", "/r"]),
            Command::Stop {
                root: Some(PathBuf::from("/r")),
                grace_ms: Some(1500)
            }
        );
        assert_eq!(
            parse_ok(&["doctor", "--root", "/r"]),
            Command::Doctor {
                root: Some(PathBuf::from("/r")),
                json: false
            }
        );
        assert_eq!(
            parse_ok(&["backup", "create", "--root", "/r"]),
            Command::BackupCreate {
                root: Some(PathBuf::from("/r"))
            }
        );
        assert_eq!(
            parse_ok(&["backup", "list", "--json"]),
            Command::BackupList {
                root: None,
                json: true
            }
        );
        assert_eq!(
            parse_ok(&["backup", "verify", "b-1", "--root", "/r"]),
            Command::BackupVerify {
                root: Some(PathBuf::from("/r")),
                backup_id: "b-1".into()
            }
        );
        assert_eq!(
            parse_ok(&["restore", "--root", "/r", "--backup", "b-1"]),
            Command::RestoreShadow {
                root: Some(PathBuf::from("/r")),
                backup_id: "b-1".into(),
                shadow: None
            }
        );
        assert_eq!(
            parse_ok(&["restore", "--root", "/r", "--backup", "b-1", "--shadow", "/s"]),
            Command::RestoreShadow {
                root: Some(PathBuf::from("/r")),
                backup_id: "b-1".into(),
                shadow: Some(PathBuf::from("/s"))
            }
        );
        assert_eq!(
            parse_ok(&["restore", "--root", "/r", "--shadow", "s-1", "--activate"]),
            Command::RestoreActivate {
                root: Some(PathBuf::from("/r")),
                shadow: "s-1".into()
            }
        );
        assert_eq!(
            parse_ok(&[
                "upgrade",
                "prepare",
                "--root",
                "/r",
                "--to-version",
                "0.4.0"
            ]),
            Command::UpgradePrepare {
                root: Some(PathBuf::from("/r")),
                target_version: "0.4.0".into()
            }
        );
        assert_eq!(
            parse_ok(&["upgrade", "rollback", "--root", "/r"]),
            Command::UpgradeRollback {
                root: Some(PathBuf::from("/r"))
            }
        );
        assert_eq!(
            parse_ok(&["upgrade", "status", "--json", "--root", "/r"]),
            Command::UpgradeStatus {
                root: Some(PathBuf::from("/r")),
                json: true
            }
        );
    }

    #[test]
    fn help_and_no_args() {
        let empty: Vec<String> = vec![];
        assert_eq!(parse(&empty), ParseOutcome::Help);
        assert_eq!(parse(&["help".to_string()]), ParseOutcome::Help);
        assert_eq!(parse(&["--help".to_string()]), ParseOutcome::Help);
        assert_eq!(
            parse(&["status".to_string(), "-h".to_string()]),
            ParseOutcome::Help
        );
    }

    #[test]
    fn rejects_unknown_commands_flags_and_missing_values() {
        assert!(parse_err(&["bogus"]).contains("unknown command"));
        assert!(parse_err(&["serve", "--json"]).contains("--json"));
        assert!(parse_err(&["status", "--bogus"]).contains("unknown option"));
        assert!(parse_err(&["status", "--root"]).contains("missing value"));
        assert!(parse_err(&["stop", "--grace-ms", "nope"]).contains("--grace-ms"));
        assert!(parse_err(&["stop", "--grace-ms", "-5"]).contains("--grace-ms"));
        assert!(parse_err(&["backup"]).contains("backup requires"));
        assert!(parse_err(&["backup", "bogus"]).contains("unknown backup"));
        assert!(parse_err(&["backup", "verify"]).contains("requires <backupId>"));
        assert!(parse_err(&["backup", "verify", "a", "b"]).contains("only one"));
        assert!(parse_err(&["backup", "create", "extra"]).contains("unexpected argument"));
        assert!(parse_err(&["restore"]).contains("restore requires"));
        assert!(parse_err(&["restore", "--shadow", "s"]).contains("restore requires"));
        assert!(parse_err(&["restore", "--activate"]).contains("restore requires"));
        assert!(
            parse_err(&["restore", "--backup", "b", "--activate"]).contains("cannot be combined")
        );
        assert!(parse_err(&["restore", "--backup", "b", "extra"]).contains("unexpected"));
        assert!(parse_err(&["upgrade"]).contains("upgrade requires"));
        assert!(parse_err(&["upgrade", "bogus"]).contains("unknown upgrade"));
        assert!(parse_err(&["upgrade", "prepare"]).contains("--to-version"));
        assert!(parse_err(&["upgrade", "rollback", "--json"]).contains("--json"));
    }
}
