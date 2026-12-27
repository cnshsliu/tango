//! Long-term team profile versions learned from structured retrospectives.
//!
//! Versions are immutable: automatic optimization, manual rollback and applying a pending
//! suggestion all append a new version. Optimizations are restricted to non-privileged fields
//! (model hints / retry preferences) and can never add capabilities, permissions, budgets or
//! weaken independent review. Team profiles stay scoped to their originating project digest.

use serde_json::{json, Value};

use crate::paths::SwarmRoot;

const MIN_EVIDENCE_RUNS: usize = 2;
const MIN_MODEL_OBSERVATIONS: i64 = 2;
/// The only retry strategies the optimizer may select.
const ALLOWED_RETRY_STRATEGIES: [&str; 2] = ["same_member", "fresh_member_when_available"];

fn invalid(message: impl Into<String>) -> String {
    message.into()
}

fn guardrail_violation(what: &str) -> String {
    // Wording matters: `profile_error` maps "must be" errors to Conflict so user-facing RPCs
    // report a policy refusal rather than an internal failure.
    invalid(format!(
        "profile suggestion must be limited to non-privileged optimization fields; {what} is not permitted by the guardrails"
    ))
}

fn read_team(root: &SwarmRoot, team_id: &str) -> Result<Value, String> {
    crate::archive::read_team(root, team_id)
}

fn write_team(root: &SwarmRoot, team_id: &str, team: &Value) -> Result<(), String> {
    crate::archive::write_team(root, team_id, team)
}

/// Returns `(effectiveVersion, effectiveConfig)` where the pinned version wins over current.
pub fn effective_profile(team: &Value) -> Result<(i64, Value), String> {
    let profile = team.get("profile").and_then(Value::as_object);
    if let Some(profile) = profile {
        let effective = profile
            .get("pinnedVersion")
            .and_then(Value::as_i64)
            .or_else(|| profile.get("currentVersion").and_then(Value::as_i64))
            .ok_or_else(|| invalid("team profile has no currentVersion"))?;
        let versions = profile
            .get("versions")
            .and_then(Value::as_array)
            .ok_or_else(|| invalid("team profile has no versions"))?;
        let version = versions
            .iter()
            .find(|v| v.get("version").and_then(Value::as_i64) == Some(effective))
            .ok_or_else(|| invalid(format!("profile version {effective} not found")))?;
        let config = version
            .get("config")
            .cloned()
            .ok_or_else(|| invalid("profile version has no config"))?;
        return Ok((effective, config));
    }
    // Legacy team documents without a profile get an in-memory baseline (not persisted).
    let roles = team.get("roles").cloned().unwrap_or_else(|| json!([]));
    let require_review = roles
        .as_array()
        .map(|roles| {
            roles.iter().any(|role| {
                role["capabilities"]
                    .as_array()
                    .map(|caps| caps.iter().any(|c| c == "review"))
                    .unwrap_or(false)
            })
        })
        .unwrap_or(false);
    Ok((
        0,
        json!({
            "roles": roles,
            "topology": Value::Null,
            "assignmentPreferences": {"retryStrategy": "same_member", "preferredRolesByCapability": {}},
            "modelPreferences": {},
            "verification": {"requireIndependentReview": require_review},
        }),
    ))
}

fn profile_mut(team: &mut Value) -> Result<&mut serde_json::Map<String, Value>, String> {
    if team.get("profile").map(Value::is_object) != Some(true) {
        let roles = team.get("roles").cloned().unwrap_or_else(|| json!([]));
        let require_review = roles
            .as_array()
            .map(|roles| {
                roles.iter().any(|role| {
                    role["capabilities"]
                        .as_array()
                        .map(|caps| caps.iter().any(|c| c == "review"))
                        .unwrap_or(false)
                })
            })
            .unwrap_or(false);
        team["profile"] = json!({
            "currentVersion": 1,
            "pinnedVersion": Value::Null,
            "autoOptimize": true,
            "pendingSuggestion": Value::Null,
            "evaluations": [],
            "versions": [{
                "version": 1,
                "createdAtMs": crate::util::now_ms(),
                "source": "baseline",
                "basis": {"reason": "baseline materialized from legacy team roles"},
                "impactPrediction": "baseline profile; no behavior change predicted",
                "evaluationWindow": {"runs": 2, "completedRuns": 0},
                "rollbackVersion": Value::Null,
                "config": {
                    "roles": roles,
                    "topology": Value::Null,
                    "assignmentPreferences": {"retryStrategy": "same_member", "preferredRolesByCapability": {}},
                    "modelPreferences": {},
                    "verification": {"requireIndependentReview": require_review},
                },
                "metrics": Value::Null,
            }],
        });
    }
    let profile = team
        .get_mut("profile")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| invalid("team profile is not an object"))?;
    ensure_model_policy(profile)?;
    Ok(profile)
}

/// Models listed in a role config are the models the team already runs under its existing
/// authorization. Seeding the policy from them (once, lazily — including for legacy profiles)
/// means automatic optimization can never introduce a model class the team was never granted,
/// regardless of how much faster an unlisted model looks in the observations.
fn ensure_model_policy(profile: &mut serde_json::Map<String, Value>) -> Result<(), String> {
    let has_models = profile
        .get("modelPolicy")
        .and_then(|policy| policy.get("allowedModels"))
        .and_then(Value::as_array)
        .map(|models| !models.is_empty())
        .unwrap_or(false);
    if has_models {
        return Ok(());
    }
    let version = current_version(profile)?;
    let config = version_by_number(profile, version)?["config"].clone();
    let mut models: Vec<String> = config["roles"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|role| role["model"].as_str().map(str::to_string))
        .filter(|model| !model.is_empty())
        .collect();
    models.sort();
    models.dedup();
    if !models.is_empty() {
        profile.insert(
            "modelPolicy".into(),
            json!({
                "allowedModels": models,
                "seededFrom": "models already present in the team's role configuration",
                "note": "automatic optimization cannot select models outside this set; widening it is a user decision",
            }),
        );
    }
    Ok(())
}

fn version_by_number<'a>(
    profile: &'a serde_json::Map<String, Value>,
    version: i64,
) -> Result<&'a Value, String> {
    profile
        .get("versions")
        .and_then(Value::as_array)
        .and_then(|versions| {
            versions
                .iter()
                .find(|v| v.get("version").and_then(Value::as_i64) == Some(version))
        })
        .ok_or_else(|| invalid(format!("profile version {version} not found")))
}

fn current_version(profile: &serde_json::Map<String, Value>) -> Result<i64, String> {
    profile
        .get("currentVersion")
        .and_then(Value::as_i64)
        .ok_or_else(|| invalid("team profile has no currentVersion"))
}

fn current_config(profile: &serde_json::Map<String, Value>) -> Result<Value, String> {
    let version = current_version(profile)?;
    Ok(version_by_number(profile, version)?["config"].clone())
}

/// Recursive value diff with JSON-pointer-like paths (sorted keys for deterministic output).
pub fn diff_json(from: &Value, to: &Value) -> Vec<Value> {
    fn walk(path: &str, from: &Value, to: &Value, out: &mut Vec<Value>) {
        if from == to {
            return;
        }
        match (from, to) {
            (Value::Object(a), Value::Object(b)) => {
                let mut keys: Vec<&String> = a.keys().chain(b.keys()).collect();
                keys.sort();
                keys.dedup();
                for key in keys {
                    let child = if path.is_empty() {
                        key.to_string()
                    } else {
                        format!("{path}.{key}")
                    };
                    match (a.get(key), b.get(key)) {
                        (Some(left), Some(right)) => walk(&child, left, right, out),
                        (Some(left), None) => out.push(json!({
                            "path": child,
                            "kind": "removed",
                            "from": left,
                            "to": Value::Null,
                        })),
                        (None, Some(right)) => out.push(json!({
                            "path": child,
                            "kind": "added",
                            "from": Value::Null,
                            "to": right,
                        })),
                        (None, None) => {}
                    }
                }
            }
            _ => out.push(json!({
                "path": path,
                "kind": "changed",
                "from": from,
                "to": to,
            })),
        }
    }
    let mut changes = Vec::new();
    walk("", from, to, &mut changes);
    changes
}

pub fn get_profile(root: &SwarmRoot, params: &Value) -> Result<Value, String> {
    let team_id = params
        .get("teamId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid("teamId must be a non-empty string"))?;
    let team = read_team(root, team_id)?;
    let (effective_version, effective_config) = effective_profile(&team)?;
    Ok(json!({
        "teamId": team_id,
        "projectScopeHash": team.get("projectScopeHash").cloned().unwrap_or(Value::Null),
        "effectiveVersion": effective_version,
        "effectiveConfig": effective_config,
        "profile": team.get("profile").cloned().unwrap_or(Value::Null),
    }))
}

pub fn diff_profile(root: &SwarmRoot, params: &Value) -> Result<Value, String> {
    let team_id = params
        .get("teamId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid("teamId must be a non-empty string"))?;
    let from_version = params
        .get("fromVersion")
        .and_then(Value::as_i64)
        .ok_or_else(|| invalid("fromVersion must be an integer"))?;
    let to_version = params
        .get("toVersion")
        .and_then(Value::as_i64)
        .ok_or_else(|| invalid("toVersion must be an integer"))?;
    let team = read_team(root, team_id)?;
    let profile = team
        .get("profile")
        .and_then(Value::as_object)
        .ok_or_else(|| invalid("team has no profile"))?;
    let from = version_by_number(profile, from_version)?;
    let to = version_by_number(profile, to_version)?;
    Ok(json!({
        "teamId": team_id,
        "fromVersion": from_version,
        "toVersion": to_version,
        "changes": diff_json(&from["config"], &to["config"]),
        "from": {
            "createdAtMs": from["createdAtMs"],
            "source": from["source"],
            "basis": from["basis"],
            "metrics": from["metrics"],
        },
        "to": {
            "createdAtMs": to["createdAtMs"],
            "source": to["source"],
            "basis": to["basis"],
            "metrics": to["metrics"],
        },
    }))
}

type Events = Vec<(String, Value)>;

pub fn pin_profile(
    root: &SwarmRoot,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Events), String> {
    let team_id = params
        .get("teamId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid("teamId must be a non-empty string"))?;
    let mut team = read_team(root, team_id)?;
    let profile = profile_mut(&mut team)?;
    let current = current_version(profile)?;
    let version = match params.get("version") {
        None | Some(Value::Null) => current,
        Some(value) => value
            .as_i64()
            .ok_or_else(|| invalid("version must be an integer"))?,
    };
    version_by_number(profile, version)?;
    let before = profile.get("pinnedVersion").cloned().unwrap_or(Value::Null);
    profile.insert("pinnedVersion".into(), json!(version));
    let reason = params
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    write_team(root, team_id, &team)?;
    let event = json!({
        "teamId": team_id,
        "pinnedVersion": version,
        "beforeVersion": before,
        "currentVersion": current,
        "reason": reason,
        "pinnedAtMs": now_ms,
    });
    Ok((
        json!({
            "teamId": team_id,
            "pinnedVersion": version,
            "currentVersion": current,
        }),
        vec![("profile.pinned".into(), event)],
    ))
}

fn apply_pending_locked(
    team_id: &str,
    profile: &mut serde_json::Map<String, Value>,
    now_ms: i64,
) -> Result<(i64, i64, Value, Value), String> {
    let pending = profile
        .get("pendingSuggestion")
        .filter(|v| v.is_object())
        .cloned()
        .ok_or_else(|| invalid("no pending profile suggestion to apply"))?;
    let current = current_version(profile)?;
    let base = pending
        .get("baseVersion")
        .and_then(Value::as_i64)
        .unwrap_or(-1);
    if base != current {
        return Err(invalid(format!(
            "pending suggestion is stale (based on version {base}, current is {current})"
        )));
    }
    let proposed = pending
        .get("proposedConfig")
        .cloned()
        .ok_or_else(|| invalid("pending suggestion has no proposedConfig"))?;
    // Guardrails are re-checked at apply time: suggestions written by older runtimes or
    // altered team documents can only take effect when their diff stays within the
    // non-privileged optimization fields.
    let current_cfg = current_config(profile)?;
    let allowed = allowed_models(profile, &current_cfg);
    validate_profile_change(&current_cfg, &proposed, &allowed)?;
    let new_version = current + 1;
    let basis = pending.get("basis").cloned().unwrap_or_else(|| json!({}));
    let metrics = pending
        .get("metrics")
        .filter(|v| !v.is_null())
        .cloned()
        .or_else(|| basis.get("metrics").cloned())
        .unwrap_or(Value::Null);
    let entry = json!({
        "version": new_version,
        "createdAtMs": now_ms,
        "source": "suggestion_applied",
        "basis": basis,
        "impactPrediction": pending.get("impactPrediction").cloned().unwrap_or(Value::Null),
        "evaluationWindow": pending.get("evaluationWindow").cloned().unwrap_or(Value::Null),
        "rollbackVersion": current,
        "config": proposed,
        "metrics": metrics,
    });
    profile
        .get_mut("versions")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| invalid("team profile has no versions"))?
        .push(entry);
    profile.insert("currentVersion".into(), json!(new_version));
    profile.insert("pendingSuggestion".into(), Value::Null);
    let _ = team_id;
    Ok((current, new_version, proposed, pending))
}

pub fn unpin_profile(
    root: &SwarmRoot,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Events), String> {
    let team_id = params
        .get("teamId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid("teamId must be a non-empty string"))?;
    let apply_pending = params
        .get("applyPending")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut team = read_team(root, team_id)?;
    let profile = profile_mut(&mut team)?;
    let before = profile.get("pinnedVersion").cloned().unwrap_or(Value::Null);
    profile.insert("pinnedVersion".into(), Value::Null);
    let mut events: Events = vec![(
        "profile.unpinned".into(),
        json!({
            "teamId": team_id,
            "beforeVersion": before,
            "applyPending": apply_pending,
            "atMs": now_ms,
        }),
    )];
    let mut applied_version = Value::Null;
    if apply_pending && profile.get("pendingSuggestion").map(Value::is_object) == Some(true) {
        match apply_pending_locked(team_id, profile, now_ms) {
            Ok((previous, new_version, proposed, pending)) => {
                applied_version = json!(new_version);
                events.push((
                    "profile.version_created".into(),
                    json!({
                        "teamId": team_id,
                        "version": new_version,
                        "previousVersion": previous,
                        "source": "suggestion_applied",
                        "changes": pending.get("diff").cloned().unwrap_or_else(|| json!([])),
                        "rollbackVersion": previous,
                        "evaluationWindow": pending.get("evaluationWindow").cloned().unwrap_or(Value::Null),
                    }),
                ));
                let _ = proposed;
            }
            Err(reason) => {
                // Old entries and altered documents must not block the user's unpin: discard
                // the inapplicable suggestion explicitly and keep auditing the reason.
                profile.insert("pendingSuggestion".into(), Value::Null);
                events.push((
                    "profile.suggestion_discarded".into(),
                    json!({
                        "teamId": team_id,
                        "reason": reason,
                        "atMs": now_ms,
                    }),
                ));
            }
        }
    }
    let final_current = current_version(profile)?;
    write_team(root, team_id, &team)?;
    Ok((
        json!({
            "teamId": team_id,
            "pinnedVersion": Value::Null,
            "appliedVersion": applied_version,
            "currentVersion": final_current,
        }),
        events,
    ))
}

pub fn apply_suggestion(
    root: &SwarmRoot,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Events), String> {
    let team_id = params
        .get("teamId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid("teamId must be a non-empty string"))?;
    let mut team = read_team(root, team_id)?;
    let profile = profile_mut(&mut team)?;
    if profile
        .get("pinnedVersion")
        .and_then(Value::as_i64)
        .is_some()
    {
        return Err("profile is pinned; unpin it before applying a suggestion".into());
    }
    let (previous, new_version, _proposed, pending) =
        apply_pending_locked(team_id, profile, now_ms)?;
    write_team(root, team_id, &team)?;
    Ok((
        json!({
            "teamId": team_id,
            "appliedVersion": new_version,
            "currentVersion": new_version,
        }),
        vec![(
            "profile.version_created".into(),
            json!({
                "teamId": team_id,
                "version": new_version,
                "previousVersion": previous,
                "source": "suggestion_applied",
                "changes": pending.get("diff").cloned().unwrap_or_else(|| json!([])),
                "rollbackVersion": previous,
                "evaluationWindow": pending.get("evaluationWindow").cloned().unwrap_or(Value::Null),
            }),
        )],
    ))
}

pub fn rollback_profile(
    root: &SwarmRoot,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Events), String> {
    let team_id = params
        .get("teamId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid("teamId must be a non-empty string"))?;
    let to_version = params
        .get("toVersion")
        .and_then(Value::as_i64)
        .ok_or_else(|| invalid("toVersion must be an integer"))?;
    let mut team = read_team(root, team_id)?;
    let profile = profile_mut(&mut team)?;
    version_by_number(profile, to_version)?;
    let current = current_version(profile)?;
    let restored = version_by_number(profile, to_version)?["config"].clone();
    let new_version = current + 1;
    let reason = params
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or("manual rollback")
        .to_string();
    let entry = json!({
        "version": new_version,
        "createdAtMs": now_ms,
        "source": "rollback",
        "basis": {"fromVersion": current, "toVersion": to_version, "reason": reason},
        "impactPrediction": format!("restores configuration of version {to_version}; applies to future runs only"),
        "evaluationWindow": {"runs": 2, "completedRuns": 0},
        "rollbackVersion": current,
        "config": restored,
        "metrics": {"restoredFromVersion": to_version},
    });
    profile
        .get_mut("versions")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| invalid("team profile has no versions"))?
        .push(entry);
    profile.insert("currentVersion".into(), json!(new_version));
    // A manual rollback is an explicit override: clear pin and discard stale pending suggestion.
    profile.insert("pinnedVersion".into(), Value::Null);
    profile.insert("pendingSuggestion".into(), Value::Null);
    write_team(root, team_id, &team)?;
    Ok((
        json!({
            "teamId": team_id,
            "version": new_version,
            "restoredFromVersion": to_version,
            "currentVersion": new_version,
        }),
        vec![(
            "profile.rolled_back".into(),
            json!({
                "teamId": team_id,
                "newVersion": new_version,
                "restoredFromVersion": to_version,
                "previousVersion": current,
                "reason": reason,
                "atMs": now_ms,
            }),
        )],
    ))
}

pub fn set_auto_optimize(
    root: &SwarmRoot,
    params: &Value,
    now_ms: i64,
) -> Result<(Value, Events), String> {
    let team_id = params
        .get("teamId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid("teamId must be a non-empty string"))?;
    let enabled = params
        .get("enabled")
        .and_then(Value::as_bool)
        .ok_or_else(|| invalid("enabled must be a boolean"))?;
    let mut team = read_team(root, team_id)?;
    let profile = profile_mut(&mut team)?;
    let before = profile
        .get("autoOptimize")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    profile.insert("autoOptimize".into(), json!(enabled));
    write_team(root, team_id, &team)?;
    Ok((
        json!({"teamId": team_id, "autoOptimize": enabled}),
        vec![(
            "profile.auto_optimize_changed".into(),
            json!({
                "teamId": team_id,
                "before": before,
                "after": enabled,
                "changedBy": params.get("changedBy").and_then(Value::as_str).unwrap_or("user"),
                "reason": params.get("reason").and_then(Value::as_str).unwrap_or(""),
                "atMs": now_ms,
            }),
        )],
    ))
}

struct ModelAggregate {
    role: String,
    model: String,
    attempts: i64,
    completed_tasks: i64,
    first_attempt_completions: i64,
}

fn aggregate_model_stats(retros: &[&Value]) -> Vec<ModelAggregate> {
    let mut out: Vec<ModelAggregate> = Vec::new();
    for retro in retros {
        for stat in retro["modelStats"].as_array().into_iter().flatten() {
            let Some(role) = stat["role"].as_str() else {
                continue;
            };
            let Some(model) = stat["model"].as_str() else {
                continue;
            };
            if model == "unspecified" {
                continue;
            }
            let attempts = stat["attempts"].as_i64().unwrap_or(0);
            let completed_tasks = stat["completedTasks"].as_i64().unwrap_or(0);
            let first = stat["firstAttemptCompletions"].as_i64().unwrap_or(0);
            if let Some(found) = out
                .iter_mut()
                .find(|entry| entry.role == role && entry.model == model)
            {
                found.attempts += attempts;
                found.completed_tasks += completed_tasks;
                found.first_attempt_completions += first;
            } else {
                out.push(ModelAggregate {
                    role: role.to_string(),
                    model: model.to_string(),
                    attempts,
                    completed_tasks,
                    first_attempt_completions: first,
                });
            }
        }
    }
    out.sort_by(|a, b| a.role.cmp(&b.role).then(a.model.cmp(&b.model)));
    out
}

/// Resolves the model allowlist for optimization decisions: the seeded `modelPolicy`, falling
/// back to the models already present in the current config's roles (identical for legacy
/// profiles that predate explicit policy seeding).
fn allowed_models(
    profile: &serde_json::Map<String, Value>,
    current_cfg: &Value,
) -> std::collections::BTreeSet<String> {
    let mut out = std::collections::BTreeSet::new();
    if let Some(models) = profile
        .get("modelPolicy")
        .and_then(|policy| policy.get("allowedModels"))
        .and_then(Value::as_array)
    {
        for model in models {
            if let Some(name) = model.as_str().filter(|s| !s.is_empty()) {
                out.insert(name.to_string());
            }
        }
    }
    if out.is_empty() {
        for role in current_cfg["roles"].as_array().into_iter().flatten() {
            if let Some(model) = role["model"].as_str().filter(|s| !s.is_empty()) {
                out.insert(model.to_string());
            }
        }
    }
    out
}

/// Per-role comparability verdict across the evidence-sufficient runs. A role is only
/// comparable when every contributing run carries comparability data and reports exactly the
/// same (non-empty) task capability-shape set for it — otherwise the runs did different kinds
/// of work and ranking models across them would compare unrelated task types.
fn compute_role_comparability(contributing: &[&Value], role_names: &[String]) -> Vec<Value> {
    let legacy = contributing
        .iter()
        .any(|retro| retro.get("roleComparability").and_then(Value::as_array).is_none());
    let mut unique_roles = role_names.to_vec();
    unique_roles.sort();
    unique_roles.dedup();
    unique_roles
        .iter()
        .map(|role| {
            if legacy {
                return json!({
                    "role": role,
                    "comparable": false,
                    "reason": "a contributing retrospective predates role comparability data; refusing to compare",
                });
            }
            let shape_sets: Vec<Option<std::collections::BTreeSet<String>>> = contributing
                .iter()
                .map(|retro| {
                    retro["roleComparability"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .find(|entry| entry["role"].as_str() == Some(role.as_str()))
                        .map(|entry| {
                            entry["shapes"]
                                .as_array()
                                .cloned()
                                .unwrap_or_default()
                                .iter()
                                .filter_map(|shape| {
                                    shape["capabilities"]
                                        .as_array()
                                        .map(|caps| serde_json::to_string(caps).unwrap_or_default())
                                })
                                .collect::<std::collections::BTreeSet<String>>()
                        })
                })
                .collect();
            if shape_sets.iter().any(|set| set.is_none()) {
                return json!({
                    "role": role,
                    "comparable": false,
                    "reason": "role not observed with tasks in every evidence-sufficient run",
                });
            }
            let sets: Vec<std::collections::BTreeSet<String>> =
                shape_sets.into_iter().flatten().collect();
            let first = &sets[0];
            let same = sets.iter().all(|set| set == first);
            if same && !first.is_empty() {
                json!({ "role": role, "comparable": true, "shapeCount": first.len() })
            } else {
                json!({
                    "role": role,
                    "comparable": false,
                    "reason": "task capability shapes differ across the contributing runs; the runs did different kinds of work",
                })
            }
        })
        .collect()
}

/// Guardrail check for any proposed profile change (used both when the optimizer generates a
/// candidate and when a pending suggestion is applied, so entries written by older runtimes or
/// hand-tampered documents can never bypass the policy). Only model hints within the team's
/// authorized model set, the retry strategy, and a strict tightening of the independent-review
/// requirement may change; capabilities, names, topology, grants and budgets never do.
fn validate_profile_change(
    current: &Value,
    proposed: &Value,
    allowed: &std::collections::BTreeSet<String>,
) -> Result<(), String> {
    for change in diff_json(current, proposed) {
        let path = change["path"].as_str().unwrap_or("");
        if path == "modelPreferences" || path.starts_with("modelPreferences.") {
            continue;
        }
        if path == "assignmentPreferences.retryStrategy" {
            let to = change["to"].as_str().unwrap_or("");
            if !ALLOWED_RETRY_STRATEGIES.contains(&to) {
                return Err(guardrail_violation(&format!(
                    "assignmentPreferences.retryStrategy value {to:?}"
                )));
            }
            continue;
        }
        if path == "verification.requireIndependentReview" {
            if change["to"].as_bool() != Some(true) {
                return Err(guardrail_violation(
                    "verification.requireIndependentReview can only be tightened to true",
                ));
            }
            continue;
        }
        if path == "roles" {
            roles_within_guardrails(&change["from"], &change["to"], allowed)?;
            continue;
        }
        return Err(guardrail_violation(path));
    }
    Ok(())
}

fn roles_within_guardrails(
    from: &Value,
    to: &Value,
    allowed: &std::collections::BTreeSet<String>,
) -> Result<(), String> {
    let (Some(from_roles), Some(to_roles)) = (from.as_array(), to.as_array()) else {
        return Err(guardrail_violation("roles must remain an array"));
    };
    if from_roles.len() != to_roles.len() {
        return Err(guardrail_violation("roles cannot be added or removed"));
    }
    for (from_role, to_role) in from_roles.iter().zip(to_roles.iter()) {
        for field in ["role", "name", "capabilities"] {
            if from_role[field] != to_role[field] {
                return Err(guardrail_violation(&format!("roles[].{field} cannot change")));
            }
        }
        if from_role["model"] != to_role["model"] {
            let model = to_role["model"].as_str().unwrap_or("");
            if !allowed.contains(model) {
                return Err(guardrail_violation(
                    "roles[].model must stay within the team's authorized model set",
                ));
            }
        }
    }
    Ok(())
}

fn safest_profile_candidate(
    current: &Value,
    retros: &[&Value],
    stats: &[ModelAggregate],
    comparability: &[Value],
    allowed: &std::collections::BTreeSet<String>,
) -> Value {
    let mut candidate = current.clone();
    let roles = candidate["roles"].clone();
    // 1. Model preference: only when at least two models for a role each have >= 2
    //    observations drawn from evidence-sufficient runs whose task shapes are comparable
    //    for that role, and only when the preferred model is within the team's authorized
    //    model policy (speed can never smuggle in an unauthorized model class).
    let mut role_names: Vec<String> = roles
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| r["role"].as_str().map(str::to_string))
        .collect();
    role_names.sort();
    role_names.dedup();
    for role_name in role_names {
        let comparable = comparability
            .iter()
            .find(|entry| entry["role"].as_str() == Some(role_name.as_str()))
            .map(|entry| entry["comparable"].as_bool().unwrap_or(false))
            .unwrap_or(false);
        if !comparable {
            continue;
        }
        let mut candidates: Vec<&ModelAggregate> = stats
            .iter()
            .filter(|s| s.role == role_name && s.attempts >= MIN_MODEL_OBSERVATIONS)
            .collect();
        if candidates.len() < 2 {
            continue;
        }
        candidates.sort_by(|a, b| {
            let rate_a = a.first_attempt_completions as f64 / a.attempts.max(1) as f64;
            let rate_b = b.first_attempt_completions as f64 / b.attempts.max(1) as f64;
            rate_b
                .partial_cmp(&rate_a)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(
                    b.first_attempt_completions
                        .cmp(&a.first_attempt_completions),
                )
                .then(b.completed_tasks.cmp(&a.completed_tasks))
                .then(a.model.cmp(&b.model))
        });
        let best = candidates[0];
        let runner_up = candidates[1];
        if !allowed.contains(&best.model) {
            continue;
        }
        let best_rate = best.first_attempt_completions as f64 / best.attempts.max(1) as f64;
        let other_rate =
            runner_up.first_attempt_completions as f64 / runner_up.attempts.max(1) as f64;
        if best_rate <= other_rate && best.completed_tasks <= runner_up.completed_tasks {
            continue;
        }
        if let Some(model_prefs) = candidate
            .get_mut("modelPreferences")
            .and_then(Value::as_object_mut)
        {
            model_prefs.insert(role_name.clone(), json!(best.model));
        }
        if let Some(roles) = candidate.get_mut("roles").and_then(Value::as_array_mut) {
            for role in roles {
                if role["role"].as_str() == Some(role_name.as_str()) {
                    role["model"] = json!(best.model);
                }
            }
        }
    }
    // 2. Retry strategy from observed attempts (safe, shape-agnostic scheduling preference).
    let completed: f64 = retros
        .iter()
        .map(|r| r["metrics"]["tasksCompleted"].as_f64().unwrap_or(0.0))
        .sum();
    let attempts: f64 = retros
        .iter()
        .map(|r| {
            let avg = r["metrics"]["averageAttempts"].as_f64().unwrap_or(0.0);
            let count = r["metrics"]["tasksCompleted"].as_f64().unwrap_or(0.0);
            avg * count
        })
        .sum();
    let avg_attempts = if completed > 0.0 {
        attempts / completed
    } else {
        0.0
    };
    if avg_attempts > 1.05 {
        if let Some(prefs) = candidate
            .get_mut("assignmentPreferences")
            .and_then(Value::as_object_mut)
        {
            prefs.insert("retryStrategy".into(), json!("fresh_member_when_available"));
        }
    }
    // 3. Guardrail: never disable an independent review requirement (only preserve or tighten).
    let original_review = current["verification"]["requireIndependentReview"]
        .as_bool()
        .unwrap_or(false);
    let has_reviewer_role = candidate["roles"]
        .as_array()
        .map(|roles| {
            roles.iter().any(|role| {
                role["capabilities"]
                    .as_array()
                    .map(|caps| caps.iter().any(|c| c == "review"))
                    .unwrap_or(false)
            })
        })
        .unwrap_or(false);
    let candidate_review = original_review
        || (has_reviewer_role
            && retros
                .iter()
                .any(|r| r["metrics"]["averageAttempts"].as_f64().unwrap_or(0.0) > 1.05));
    if let Some(verification) = candidate
        .get_mut("verification")
        .and_then(Value::as_object_mut)
    {
        verification.insert("requireIndependentReview".into(), json!(candidate_review));
    }
    candidate
}

/// Called after a retrospective is written. Appends an evaluation record, and when evidence
/// across >= 2 same-project completed runs supports it, creates a new immutable profile version
/// (or stores a pending suggestion when the profile is pinned).
pub fn apply_retrospective(root: &SwarmRoot, retro: &Value, now_ms: i64) -> Result<Events, String> {
    let Some(team_id) = retro["teamId"].as_str().filter(|s| !s.is_empty()) else {
        return Ok(Vec::new());
    };
    let path = crate::archive::team_path(root, team_id);
    if !path.exists() {
        return Ok(Vec::new());
    }
    let mut team = read_team(root, team_id)?;
    // Project isolation: a team profile never ingests another project's run.
    if team.get("projectScopeHash").cloned().unwrap_or(Value::Null)
        != retro
            .get("projectScopeHash")
            .cloned()
            .unwrap_or(Value::Null)
    {
        return Ok(Vec::new());
    }
    let all_retros = crate::retrospective::list_documents(root)?;
    let scoped: Vec<Value> = all_retros
        .into_iter()
        .filter(|doc| {
            doc["teamId"].as_str() == Some(team_id)
                && doc.get("projectScopeHash").cloned().unwrap_or(Value::Null)
                    == retro
                        .get("projectScopeHash")
                        .cloned()
                        .unwrap_or(Value::Null)
        })
        .collect();
    let _scoped_count = scoped.len();
    // Only evidence-sufficient runs enter the comparison pool; thinner runs stay as recorded
    // measurements but can never complete a reproduction requirement or supply observations.
    let contributing: Vec<&Value> = scoped
        .iter()
        .filter(|doc| doc["evidenceSufficiency"].as_str() == Some("sufficient"))
        .collect();
    let contributing_count = contributing.len();
    let usable_for_optimization = contributing
        .iter()
        .any(|doc| doc["retrospectiveId"] == retro["retrospectiveId"]);
    let profile = profile_mut(&mut team)?;
    let current = current_version(profile)?;
    let effective = profile
        .get("pinnedVersion")
        .and_then(Value::as_i64)
        .unwrap_or(current);
    // Evaluation metadata is append-only measurement, not a profile version.
    if let Some(evaluations) = profile.get_mut("evaluations").and_then(Value::as_array_mut) {
        evaluations.push(json!({
            "version": effective,
            "retrospectiveId": retro["retrospectiveId"],
            "swarmId": retro["swarmId"],
            "observedAtMs": now_ms,
            "metrics": retro["metrics"],
            "modelStats": retro["modelStats"],
            "confidence": retro["confidence"],
            "evidenceSufficiency": retro["evidenceSufficiency"],
            "usableForOptimization": usable_for_optimization,
        }));
        if evaluations.len() > 200 {
            let drain = evaluations.len() - 200;
            evaluations.drain(0..drain);
        }
    }
    let auto_optimize = profile
        .get("autoOptimize")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let events = if !auto_optimize || contributing_count < MIN_EVIDENCE_RUNS {
        write_team(root, team_id, &team)?;
        Vec::new()
    } else {
        let stats = aggregate_model_stats(&contributing);
        let total_completed: i64 = contributing
            .iter()
            .map(|r| r["metrics"]["tasksCompleted"].as_i64().unwrap_or(0))
            .sum();
        if total_completed < 2 {
            write_team(root, team_id, &team)?;
            return Ok(Vec::new());
        }
        let current_cfg = current_config(profile)?;
        let allowed = allowed_models(profile, &current_cfg);
        let role_names: Vec<String> = current_cfg["roles"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|r| r["role"].as_str().map(str::to_string))
            .collect();
        let comparability = compute_role_comparability(&contributing, &role_names);
        let candidate = safest_profile_candidate(
            &current_cfg,
            &contributing,
            &stats,
            &comparability,
            &allowed,
        );
        if candidate == current_cfg {
            write_team(root, team_id, &team)?;
            return Ok(Vec::new());
        }
        // Defensive self-check: even if candidate construction above ever regressed, a
        // guardrail-violating candidate is never persisted as a version or suggestion.
        if let Err(reason) = validate_profile_change(&current_cfg, &candidate, &allowed) {
            write_team(root, team_id, &team)?;
            return Ok(vec![(
                "profile.optimization_blocked".into(),
                json!({
                    "teamId": team_id,
                    "swarmId": retro["swarmId"],
                    "reason": reason,
                    "atMs": now_ms,
                }),
            )]);
        }
        let changes = diff_json(&current_cfg, &candidate);
        let avg_attempts = {
            let completed: f64 = contributing
                .iter()
                .map(|r| r["metrics"]["tasksCompleted"].as_f64().unwrap_or(0.0))
                .sum();
            let attempts: f64 = contributing
                .iter()
                .map(|r| {
                    r["metrics"]["averageAttempts"].as_f64().unwrap_or(0.0)
                        * r["metrics"]["tasksCompleted"].as_f64().unwrap_or(0.0)
                })
                .sum();
            if completed > 0.0 {
                attempts / completed
            } else {
                0.0
            }
        };
        let first_pass_rate = {
            let completed: f64 = contributing
                .iter()
                .map(|r| r["metrics"]["tasksCompleted"].as_f64().unwrap_or(0.0))
                .sum();
            let first: f64 = contributing
                .iter()
                .map(|r| {
                    r["metrics"]["firstPassRate"].as_f64().unwrap_or(0.0)
                        * r["metrics"]["tasksCompleted"].as_f64().unwrap_or(0.0)
                })
                .sum();
            if completed > 0.0 {
                first / completed
            } else {
                0.0
            }
        };
        let basis_metrics = json!({
            "observedRuns": contributing_count,
            "tasksCompleted": total_completed,
            "averageAttempts": avg_attempts,
            "firstPassRate": first_pass_rate,
            "modelStats": stats.iter().map(|s| json!({
                "role": s.role,
                "model": s.model,
                "attempts": s.attempts,
                "completedTasks": s.completed_tasks,
                "firstAttemptCompletions": s.first_attempt_completions,
            })).collect::<Vec<_>>(),
        });
        let retrospective_ids: Vec<Value> = contributing
            .iter()
            .filter_map(|r| r["retrospectiveId"].as_str().map(Value::from))
            .collect();
        let comparability_block = json!({
            "comparableRuns": contributing_count,
            "roles": comparability,
        });
        let suggestion = json!({
            "proposedConfig": candidate,
            "baseVersion": current,
            "diff": changes,
            "basis": {
                "reason": "repeated comparable evidence-backed runs within the same project scope",
                "observedRuns": contributing_count,
                "retrospectiveIds": retrospective_ids,
                "metrics": basis_metrics,
                "evidenceGate": {
                    "minRuns": MIN_EVIDENCE_RUNS,
                    "requiredSufficiency": "sufficient",
                    "minObservationsPerModel": MIN_MODEL_OBSERVATIONS,
                },
                "comparability": comparability_block,
                "evidenceDesign": "observational comparison across comparable task shapes; preference change does not claim causality",
            },
            "impactPrediction": "prefer the better-observed model hints and retry preference; capabilities, permissions, budgets and independent review requirements are unchanged",
            "evaluationWindow": {"runs": 2, "completedRuns": 0, "startedAtMs": now_ms},
            "rollbackVersion": current,
            "createdAtMs": now_ms,
        });
        if let Some(pinned) = profile.get("pinnedVersion").and_then(Value::as_i64) {
            profile.insert("pendingSuggestion".into(), suggestion.clone());
            write_team(root, team_id, &team)?;
            vec![(
                "profile.suggestion_pending".into(),
                json!({
                    "teamId": team_id,
                    "teamName": team["name"],
                    "pinnedVersion": pinned,
                    "baseVersion": current,
                    "observedRuns": contributing_count,
                    "comparableRuns": contributing_count,
                    "changes": changes,
                    "metrics": basis_metrics,
                    "atMs": now_ms,
                }),
            )]
        } else {
            let new_version = current + 1;
            let metrics = suggestion["basis"]["metrics"].clone();
            let entry = json!({
                "version": new_version,
                "createdAtMs": now_ms,
                "source": "retrospective_optimization",
                "basis": suggestion["basis"],
                "impactPrediction": suggestion["impactPrediction"],
                "evaluationWindow": suggestion["evaluationWindow"],
                "rollbackVersion": current,
                "config": candidate,
                "metrics": metrics,
            });
            profile
                .get_mut("versions")
                .and_then(Value::as_array_mut)
                .ok_or_else(|| invalid("team profile has no versions"))?
                .push(entry);
            profile.insert("currentVersion".into(), json!(new_version));
            profile.insert("pendingSuggestion".into(), Value::Null);
            write_team(root, team_id, &team)?;
            vec![(
                "profile.version_created".into(),
                json!({
                    "teamId": team_id,
                    "teamName": team["name"],
                    "version": new_version,
                    "previousVersion": current,
                    "source": "retrospective_optimization",
                    "observedRuns": contributing_count,
                    "comparableRuns": contributing_count,
                    "changes": changes,
                    "rollbackVersion": current,
                    "evaluationWindow": suggestion["evaluationWindow"],
                    "metrics": metrics,
                    "atMs": now_ms,
                }),
            )]
        }
    };
    Ok(events)
}
