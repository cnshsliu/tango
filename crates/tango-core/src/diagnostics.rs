//! Project checkers after write/edit (src/core/diagnostics.ts): find the project root by marker
//! files, run its own checker, append compact errors to the tool result.
use crate::lsp::npm_bin_command;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn markers(ext: &str) -> Option<&'static [&'static str]> {
    Some(match ext {
        ".ts" | ".tsx" => &["tsconfig.json"],
        ".py" => &["pyproject.toml", "setup.py", "requirements.txt"],
        ".go" => &["go.mod"],
        ".rs" => &["Cargo.toml"],
        _ => return None,
    })
}

fn checker(ext: &str, root: &str) -> Option<(String, Vec<String>)> {
    match ext {
        ".ts" | ".tsx" => npm_bin_command(root, "tsc", &["-p", root, "--noEmit"]),
        ".py" => {
            let venv = Path::new(root).join(".venv/bin/pyright");
            if venv.exists() {
                return Some((
                    venv.to_string_lossy().into_owned(),
                    vec!["--outputjson".into(), root.into()],
                ));
            }
            if let Some(c) = npm_bin_command(root, "pyright", &["--outputjson", root]) {
                return Some(c);
            }
            let ruff = Path::new(root).join(".venv/bin/ruff");
            ruff.exists().then(|| {
                (
                    ruff.to_string_lossy().into_owned(),
                    vec!["check".into(), root.into()],
                )
            })
        }
        ".go" => Some(("go".into(), vec!["vet".into(), "./...".into()])),
        ".rs" => Some((
            "cargo".into(),
            vec!["check".into(), "--message-format".into(), "short".into()],
        )),
        _ => None,
    }
}

/// Nearest directory holding one of the markers.
pub fn project_root(file: &Path, ext: &str) -> Option<PathBuf> {
    let m = markers(ext)?;
    let mut dir = file.parent()?.to_path_buf();
    loop {
        if m.iter().any(|x| dir.join(x).exists()) {
            return Some(dir);
        }
        let parent = dir.parent()?.to_path_buf();
        if parent == dir {
            return None;
        }
        dir = parent;
    }
}

fn run(cmd: &str, args: &[String], cwd: &Path, timeout: Duration) -> (String, Option<i32>) {
    let mut child = match Command::new(cmd)
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => return (format!("cannot run {cmd}: {e}"), Some(-1)),
    };
    let t0 = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if t0.elapsed() >= timeout => {
                let _ = child.kill();
                break;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(_) => break,
        }
    }
    match child.wait_with_output() {
        Ok(o) => {
            let mut out = String::from_utf8_lossy(&o.stdout).into_owned();
            out += &String::from_utf8_lossy(&o.stderr);
            (out, o.status.code())
        }
        Err(e) => (e.to_string(), Some(-1)),
    }
}

fn clip(s: &str) -> String {
    let t = crate::jsstr::trim(s);
    if crate::jsstr::len16(t) > 2000 {
        format!("{}\n…(diagnostics clipped)", crate::jsstr::take16(t, 2000))
    } else {
        t.to_string()
    }
}

/// Compact plain-text diagnostics; empty when the file looks clean or has no checker.
pub fn diagnostics_for(path: &str, cwd: &str) -> String {
    let file = crate::jsstr::js_resolve(cwd, path);
    let name = file.to_string_lossy().into_owned();
    let Some(dot) = name.rfind('.') else {
        return String::new();
    };
    let ext = &name[dot..];
    let Some(root) = project_root(&file, ext) else {
        return String::new();
    };
    let root_s = root.to_string_lossy().into_owned();
    let Some((cmd, args)) = checker(ext, &root_s) else {
        return String::new();
    };
    let t = Duration::from_secs(60);
    if ext == ".py" && cmd.ends_with("pyright") {
        let (out, code) = run(&cmd, &args, &root, t);
        let parsed = out
            .find('{')
            .and_then(|i| serde_json::from_str::<Value>(&out[i..]).ok());
        let Some(v) = parsed else {
            return if code == Some(0) {
                String::new()
            } else {
                clip(&out)
            };
        };
        let base = file
            .file_name()
            .map(|f| f.to_string_lossy().into_owned())
            .unwrap_or_default();
        let errs: Vec<String> = v["diagnostics"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter(|d| {
                        d["severity"] == "error"
                            && crate::jsstr::js_resolve(cwd, d["file"].as_str().unwrap_or(""))
                                == file
                    })
                    .map(|d| {
                        format!(
                            "{base}:{} {}",
                            d["range"]["start"]["line"]
                                .as_i64()
                                .map(|n| n.to_string())
                                .unwrap_or_else(|| "?".into()),
                            d["message"].as_str().unwrap_or("")
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        if errs.is_empty() {
            return if code == Some(0) {
                String::new()
            } else {
                clip(&out)
            };
        }
        return errs.join("\n");
    }
    if ext == ".rs" {
        let mut a = args.clone();
        a.push("--quiet".into());
        let (out, code) = run(&cmd, &a, &root, t);
        let lines: Vec<&str> = out.split('\n').filter(|l| l.contains("error")).collect();
        let joined = lines.join("\n");
        return if code == Some(0) {
            String::new()
        } else {
            clip(if lines.is_empty() { &out } else { &joined })
        };
    }
    let mut a = args.clone();
    a.extend(["--pretty".to_string(), "false".to_string()]);
    let (out, code) = run(&cmd, &a, &root, t);
    if code == Some(0) {
        return String::new();
    }
    let re = regex::Regex::new(r"^.*?/([A-Za-z0-9_.\-]+\([0-9])").unwrap();
    let cleaned: Vec<String> = out
        .split('\n')
        .map(|l| {
            let l = l.strip_prefix(".../").unwrap_or(l);
            re.replace(l, "$1").into_owned()
        })
        .collect();
    let joined = cleaned.join("\n");
    clip(if joined.is_empty() { &out } else { &joined })
}
