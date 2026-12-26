mod common;
use common::{wait_until, TestRoot};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tango_swarm::paths::SwarmRoot;
use tango_swarm::store::Store;
use tango_swarm::supervisor::*;

#[derive(Default)]
struct MemJournal {
    records: Mutex<Vec<ProcessRecord>>,
    finished: Mutex<Vec<(String, ProcessState, Option<ExitInfo>)>>,
}
impl ProcessJournal for MemJournal {
    fn starting(&self, r: &ProcessRecord) -> Result<(), String> {
        self.records.lock().unwrap().push(r.clone());
        Ok(())
    }
    fn running(&self, id: &str, pid: u32, _boot_key: Option<&str>) -> Result<(), String> {
        // The plan test asserts the journal still shows `Starting` right after
        // spawn returns, so this helper only records the pid assignment here.
        let mut rs = self.records.lock().unwrap();
        let r = rs.iter_mut().find(|x| x.id == id).unwrap();
        r.pid = Some(pid);
        Ok(())
    }
    fn finished(
        &self,
        id: &str,
        state: ProcessState,
        exit: &ExitInfo,
        ended_at_ms: i64,
    ) -> Result<(), String> {
        self.finished
            .lock()
            .unwrap()
            .push((id.to_string(), state, Some(exit.clone())));
        let mut rs = self.records.lock().unwrap();
        let r = rs.iter_mut().find(|x| x.id == id).unwrap();
        r.state = state;
        r.ended_at_ms = Some(ended_at_ms);
        r.exit = Some(exit.clone());
        Ok(())
    }
    fn orphaned(&self, _r: &ProcessRecord) -> Result<(), String> {
        Ok(())
    }
}

fn spec(t: &TestRoot, program: &str, args: &[&str]) -> ProcessSpec {
    #[allow(unused_mut)]
    let mut env: Vec<(String, String)> =
        vec![("TOP_SECRET".into(), "TOP_SECRET_VALUE".into())];
    #[cfg(windows)]
    for key in [
        "SystemRoot",
        "SYSTEMROOT",
        "WINDIR",
        "ComSpec",
        "COMSPEC",
        "PATHEXT",
        "PATH",
        "TEMP",
        "TMP",
        "USERPROFILE",
        "LOCALAPPDATA",
        "APPDATA",
        "HOMEDRIVE",
        "HOMEPATH",
        "SYSTEMDRIVE",
        "PROGRAMDATA",
        "PROGRAMFILES",
    ] {
        if let Ok(value) = std::env::var(key) {
            if !env.iter().any(|(existing, _)| existing.eq_ignore_ascii_case(key)) {
                env.push((key.to_string(), value));
            }
        }
    }
    ProcessSpec {
        program: PathBuf::from(program),
        args: args.iter().map(|s| s.to_string()).collect(),
        cwd: t.path.clone(),
        env,
        log_dir: t.path.join("logs"),
    }
}

#[test]
fn natural_exit_is_recorded_with_code_and_logs() {
    let t = TestRoot::new("sup-exit");
    std::fs::create_dir_all(t.path.join("logs")).unwrap();
    let journal = Arc::new(MemJournal::default());
    let sup = Supervisor::new(journal.clone()).unwrap();
    let (program, args): (&str, Vec<&str>) = if cfg!(windows) {
        ("cmd", vec!["/C", "echo hi & echo oops 1>&2 & exit 7"])
    } else {
        ("/bin/sh", vec!["-c", "echo hi; echo oops >&2; exit 7"])
    };
    let spec = ProcessSpec {
        args: args.iter().map(|a| a.to_string()).collect(),
        ..spec(&t, program, &[])
    };
    let spawned = sup.spawn("test", "owner", spec.clone()).unwrap();
    let rec = journal
        .records
        .lock()
        .unwrap()
        .iter()
        .find(|r| r.id == spawned.id)
        .unwrap()
        .clone();
    assert_eq!(rec.state, ProcessState::Starting);
    let exit = sup
        .wait(&spawned.id, Duration::from_secs(5))
        .unwrap()
        .expect("exit");
    assert_eq!(exit.code, Some(7));
    assert!(!exit.success);
    let logs = contact_logs(&spec.log_dir);
    assert!(logs.stdout.contains("hi"), "{logs:?}");
    assert!(logs.stderr.contains("oops"), "{logs:?}");
    let state = journal
        .records
        .lock()
        .unwrap()
        .iter()
        .find(|r| r.id == spawned.id)
        .unwrap()
        .state;
    assert_eq!(state, ProcessState::Failed);
    assert_eq!(sup.active_count(), 0);
}

#[derive(Debug)]
struct Logs {
    stdout: String,
    stderr: String,
}
fn contact_logs(dir: &std::path::Path) -> Logs {
    let files: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    let mut out = String::new();
    let mut err = String::new();
    for f in files {
        let text = std::fs::read_to_string(dir.join(&f)).unwrap_or_default();
        if f.contains("out") {
            out.push_str(&text);
        }
        if f.contains("err") {
            err.push_str(&text);
        }
    }
    Logs {
        stdout: out,
        stderr: err,
    }
}

#[cfg(unix)]
fn process_is_dead(pid: i32) -> bool {
    #[cfg(target_os = "linux")]
    if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        if let Some(close) = stat.rfind(')') {
            let state = stat.get(close + 1..).map(str::trim_start).and_then(|s| s.chars().next());
            if state == Some('Z') {
                return true; // zombie already terminated, just not reaped by a container init
            }
        }
    }
    let rc = unsafe { libc::kill(pid, 0) };
    rc == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

#[cfg(unix)]
#[test]
fn stop_terminates_supervisor_and_descendant_processes() {
    let t = TestRoot::new("sup-tree");
    std::fs::create_dir_all(t.path.join("logs")).unwrap();
    let pids = t.path.join("pids.txt");
    let script = format!(
        "echo $$ > '{}'; sleep 30 & echo $! >> '{}'; sleep 30 & wait",
        pids.display(),
        pids.display()
    );
    let journal = Arc::new(MemJournal::default());
    let sup = Supervisor::new(journal.clone()).unwrap();
    let spawned = sup
        .spawn("test", "owner", spec(&t, "/bin/sh", &["-c", &script]))
        .unwrap();
    assert!(
        wait_until(
            || std::fs::read_to_string(&pids)
                .map(|s| s.lines().count() >= 2)
                .unwrap_or(false),
            Duration::from_secs(5)
        ),
        "script did not report pids"
    );
    let ids: Vec<i32> = std::fs::read_to_string(&pids)
        .unwrap()
        .lines()
        .map(|l| l.trim().parse().unwrap())
        .collect();
    assert!(ids.len() >= 2);
    let outcome = sup.stop(&spawned.id, Duration::from_millis(300)).unwrap();
    assert!(
        matches!(outcome, StopOutcome::Signaled | StopOutcome::Killed),
        "{outcome:?}"
    );
    assert!(sup
        .wait(&spawned.id, Duration::from_secs(2))
        .unwrap()
        .is_some());
    for pid in ids {
        let dead = wait_until(
            || process_is_dead(pid),
            Duration::from_secs(3),
        );
        assert!(dead, "process {pid} survived tree stop");
    }
    assert_eq!(
        journal.records.lock().unwrap()[0].state,
        ProcessState::Stopped
    );
}

#[cfg(windows)]
#[test]
fn stop_terminates_windows_job_and_descendants() {
    let t = TestRoot::new("sup-win");
    std::fs::create_dir_all(t.path.join("logs")).unwrap();
    let locks: Vec<PathBuf> = (0..2).map(|n| t.path.join(format!("lock{n}.txt"))).collect();
    let mut child_cmds = Vec::new();
    for l in &locks {
        child_cmds.push(format!(
            "Start-Process powershell -WindowStyle Hidden -PassThru -ArgumentList @('-NoProfile','-Command','$f=[IO.File]::Open(''{}'',''Create'',''Write'',''None''); Start-Sleep 30') | Out-Null",
            l.display()));
    }
    let script = format!("{}; Start-Sleep 30", child_cmds.join("; "));
    let journal = Arc::new(MemJournal::default());
    let sup = Supervisor::new(journal.clone()).unwrap();
    let spawned = sup
        .spawn(
            "test",
            "owner",
            spec(&t, "powershell", &["-NoProfile", "-Command", &script]),
        )
        .unwrap();
    assert!(
        wait_until(
            || locks.iter().all(|l| l.exists()),
            Duration::from_secs(8)
        ),
        "children did not hold lock files"
    );
    sup.stop(&spawned.id, Duration::from_millis(300)).unwrap();
    assert!(sup
        .wait(&spawned.id, Duration::from_secs(2))
        .unwrap()
        .is_some());
    let released = wait_until(
        || {
            locks.iter().all(|l| {
                std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(l)
                    .is_ok()
            })
        },
        Duration::from_secs(5),
    );
    assert!(released, "descendant still holds an open file handle");
    assert_eq!(
        journal.records.lock().unwrap()[0].state,
        ProcessState::Stopped
    );
}

#[test]
fn persisted_spec_does_not_contain_env_secret_values() {
    let t = TestRoot::new("sup-spec");
    let s = spec(&t, "/bin/sh", &["-c", "true"]);
    let json = s.persisted_json();
    assert!(!json.contains("TOP_SECRET_VALUE"), "{json}");
    assert!(json.contains("TOP_SECRET"));
}

#[test]
fn crash_recovery_marks_running_rows_unknown_and_does_not_kill_unrelated_pid() {
    let t = TestRoot::new("sup-recover");
    let root = SwarmRoot::at(&t.path);
    root.ensure_dirs().unwrap();
    let mut store = Store::open(&root.db_path(), 3).unwrap();
    store.migrate().unwrap();
    let spec_json = r#"{"program":"/bin/sh","args":[],"cwd":"/tmp","logDir":"logs"}"#;
    for (id, state) in [("p-start", "starting"), ("p-run", "running")] {
        store
            .connection()
            .execute(
                "INSERT INTO supervised_processes(id,owner_kind,owner_id,pid,boot_key,spec_json,state,started_at_ms) \
                 VALUES(?1,'test','o',424242,NULL,?2,?3,1000)",
                rusqlite::params![id, spec_json, state],
            )
            .unwrap();
    }
    let mut unrelated = std::process::Command::new(if cfg!(windows) { "cmd" } else { "sh" })
        .args(if cfg!(windows) {
            vec!["/C", "ping -n 5 127.0.0.1 >nul"]
        } else {
            vec!["-c", "sleep 5"]
        })
        .spawn()
        .unwrap();
    let recovered = recover_orphaned_processes(&mut store, 5000).unwrap();
    assert_eq!(recovered.len(), 2);
    for r in &recovered {
        assert_eq!(r.state, ProcessState::Unknown);
    }
    assert!(store
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM supervised_processes WHERE state='unknown'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap()
        == 2);
    let event_kinds: Vec<String> = store
        .events_after(0, None, 10)
        .unwrap()
        .into_iter()
        .map(|e| e.kind)
        .collect();
    assert_eq!(
        event_kinds
            .iter()
            .filter(|k| *k == "process.recovered_orphaned")
            .count(),
        2
    );
    assert!(
        unrelated.try_wait().unwrap().is_none(),
        "unrelated process was killed"
    );
    let _ = unrelated.kill();
    let _ = unrelated.wait();
}
