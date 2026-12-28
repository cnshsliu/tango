//! Team template catalog: built-in software and non-coding scenario templates plus user/project template files.
//!
//! Templates are declarative presets only: they suggest topology, limits, roles and the initial
//! plan DAG, but never override explicit user parameters, permissions, hard budgets or
//! autonomy. Files that attempt to carry directory/tool grants, credentials or unknown fields are
//! rejected. The selected template id/version is persisted on the Swarm and emitted as an event.
//!
//! Non-coding scenario templates (research, documentation, localization, product planning,
//! operations) all reuse the Research plan mode (`planStrategy: "research"`): the same
//! research → analyze → review → verify DAG with `research`/`analysis`/`review` capabilities and
//! no Git integration, but scenario-specific step descriptions supplied by [`scenario_steps`].
//! Templates are versioned; later catalog sources (user, then project) override the same
//! id+version without mutating already-running Swarms.

use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::{json, Value};

use crate::paths::SwarmRoot;

#[derive(Debug, Clone)]
pub struct TemplateRole {
    pub role: String,
    pub name: String,
    pub capabilities: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct TeamTemplate {
    pub id: String,
    pub version: i64,
    pub source: String,
    pub name: String,
    pub description: String,
    pub tags: Vec<String>,
    pub topology: String,
    pub max_concurrency: i64,
    pub max_attempts: i64,
    pub suggested_budget_cny: f64,
    pub auto_plan: bool,
    pub plan_strategy: String,
    pub roles: Vec<TemplateRole>,
}

pub fn builtin_templates() -> Vec<TeamTemplate> {
    vec![TeamTemplate {
        id: "software-delivery".into(),
        version: 1,
        source: "builtin".into(),
        name: "Software delivery team".into(),
        description: "Implementer + tester + independent reviewer with a plan → review → verify → integrate DAG.".into(),
        tags: [
            "software", "coding", "feature", "bugfix", "refactor", "delivery",
        ]
        .iter()
        .map(|s| (*s).to_string())
        .collect(),
        topology: "adaptiveHybrid".into(),
        max_concurrency: 3,
        max_attempts: 3,
        suggested_budget_cny: 50.0,
        auto_plan: true,
        plan_strategy: "software".into(),
        roles: vec![
            TemplateRole {
                role: "implementer".into(),
                name: "implementer".into(),
                capabilities: vec!["code".into()],
            },
            TemplateRole {
                role: "tester".into(),
                name: "tester".into(),
                capabilities: vec!["test".into()],
            },
            TemplateRole {
                role: "reviewer".into(),
                name: "reviewer".into(),
                capabilities: vec!["review".into()],
            },
        ],
    },
    TeamTemplate {
        id: "research-analysis".into(),
        version: 1,
        source: "builtin".into(),
        name: "Research and analysis team".into(),
        description: "Researcher, analyst and independent reviewer for market, competitor and document analysis without Git.".into(),
        tags: ["research", "analysis", "market", "competitor", "调研", "分析", "竞品", "市场"]
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
        topology: "adaptiveHybrid".into(),
        max_concurrency: 2,
        max_attempts: 3,
        suggested_budget_cny: 20.0,
        auto_plan: true,
        plan_strategy: "research".into(),
        roles: vec![
            TemplateRole {
                role: "researcher".into(),
                name: "researcher".into(),
                capabilities: vec!["research".into()],
            },
            TemplateRole {
                role: "analyst".into(),
                name: "analyst".into(),
                capabilities: vec!["analysis".into()],
            },
            TemplateRole {
                role: "reviewer".into(),
                name: "reviewer".into(),
                capabilities: vec!["review".into()],
            },
        ],
    },
      TeamTemplate {
          id: "documentation".into(),
          version: 1,
          source: "builtin".into(),
          name: "Documentation team".into(),
          description: "Technical writer, editor and independent reviewer for user guides, manuals and release notes without Git.".into(),
          tags: [
              "documentation", "docs", "manual", "guide", "handbook", "tutorial",
              "文档", "手册", "指南", "教程",
          ]
          .iter()
          .map(|s| (*s).to_string())
          .collect(),
          topology: "adaptiveHybrid".into(),
          max_concurrency: 2,
          max_attempts: 3,
          suggested_budget_cny: 15.0,
          auto_plan: true,
          plan_strategy: "research".into(),
          roles: vec![
              TemplateRole {
                  role: "writer".into(),
                  name: "writer".into(),
                  capabilities: vec!["research".into()],
              },
              TemplateRole {
                  role: "editor".into(),
                  name: "editor".into(),
                  capabilities: vec!["analysis".into()],
              },
              TemplateRole {
                  role: "reviewer".into(),
                  name: "reviewer".into(),
                  capabilities: vec!["review".into()],
              },
          ],
      },
      TeamTemplate {
          id: "localization".into(),
          version: 1,
          source: "builtin".into(),
          name: "Localization team".into(),
          description: "Localizer, terminologist and independent reviewer for translations that preserve meaning, numbers and tone against the source and glossary.".into(),
          tags: [
              "localization", "localized", "translate", "translated", "translation",
              "l10n", "i18n", "翻译", "本地化", "术语", "译文",
          ]
          .iter()
          .map(|s| (*s).to_string())
          .collect(),
          topology: "adaptiveHybrid".into(),
          max_concurrency: 2,
          max_attempts: 3,
          suggested_budget_cny: 15.0,
          auto_plan: true,
          plan_strategy: "research".into(),
          roles: vec![
              TemplateRole {
                  role: "localizer".into(),
                  name: "localizer".into(),
                  capabilities: vec!["research".into()],
              },
              TemplateRole {
                  role: "terminologist".into(),
                  name: "terminologist".into(),
                  capabilities: vec!["analysis".into()],
              },
              TemplateRole {
                  role: "reviewer".into(),
                  name: "reviewer".into(),
                  capabilities: vec!["review".into()],
              },
          ],
      },
      TeamTemplate {
          id: "product-planning".into(),
          version: 1,
          source: "builtin".into(),
          name: "Product planning team".into(),
          description: "Product researcher, planner and independent reviewer for roadmaps, requirement breakdowns and launch plans.".into(),
          tags: [
              "product planning", "planning", "roadmap", "prd", "requirements",
              "产品规划", "规划", "路线图", "需求",
          ]
          .iter()
          .map(|s| (*s).to_string())
          .collect(),
          topology: "adaptiveHybrid".into(),
          max_concurrency: 3,
          max_attempts: 3,
          suggested_budget_cny: 25.0,
          auto_plan: true,
          plan_strategy: "research".into(),
          roles: vec![
              TemplateRole {
                  role: "researcher".into(),
                  name: "researcher".into(),
                  capabilities: vec!["research".into()],
              },
              TemplateRole {
                  role: "planner".into(),
                  name: "planner".into(),
                  capabilities: vec!["analysis".into()],
              },
              TemplateRole {
                  role: "reviewer".into(),
                  name: "reviewer".into(),
                  capabilities: vec!["review".into()],
              },
          ],
      },
      TeamTemplate {
          id: "operations".into(),
          version: 1,
          source: "builtin".into(),
          name: "Operations team".into(),
          description: "Incident investigator, responder and independent reviewer for operations timelines, runbooks and postmortems.".into(),
          tags: [
              "operations", "ops", "incident", "postmortem", "runbook", "oncall",
              "运维", "事故", "值班", "复盘", "运营",
          ]
          .iter()
          .map(|s| (*s).to_string())
          .collect(),
          topology: "adaptiveHybrid".into(),
          max_concurrency: 3,
          max_attempts: 3,
          suggested_budget_cny: 20.0,
          auto_plan: true,
          plan_strategy: "research".into(),
          roles: vec![
              TemplateRole {
                  role: "investigator".into(),
                  name: "investigator".into(),
                  capabilities: vec!["research".into()],
              },
              TemplateRole {
                  role: "responder".into(),
                  name: "responder".into(),
                  capabilities: vec!["analysis".into()],
              },
              TemplateRole {
                  role: "reviewer".into(),
                  name: "reviewer".into(),
                  capabilities: vec!["review".into()],
              },
          ],
      },
  ]}

/// Scenario-specific step descriptions for the shared Research plan DAG.
///
/// Every non-coding scenario template (`planStrategy: "research"`) reuses the same
/// research → analyze → review → verify task graph, refs, capabilities
/// (`research`/`analysis`/`review`) and dependency chain; only the first three task
/// descriptions differ per scenario. Returns the base description for the `research`,
/// `analyze` and `review` steps (the final `verify` step is scenario-agnostic), or `None`
/// for ids without a research-strategy scenario — callers then fall back to the
/// `research-analysis` texts.
///
/// Wiring contract for `collab.rs`: the returned strings are description *prefixes*;
/// keep the existing suffixes (`" for the goal: {goal}"` for steps 0/1, `": {goal}"` for
/// step 2) so research-analysis output stays byte-identical.
pub(crate) fn scenario_steps(template_id: &str) -> Option<[&'static str; 3]> {
    match template_id {
        "research-analysis" => Some([
            "Collect source-backed facts with citations, dates, amounts and currencies",
            "Analyze the collected research, separate facts from assumptions and produce the report",
            "Independently review the research and analysis deliverables against the goal and acceptance criteria, recording discrepancies and gaps",
        ]),
        "documentation" => Some([
            "Collect the source material, existing documents and audience expectations with references",
            "Draft and structure the documentation deliverable from the collected material, covering setup, usage and troubleshooting",
            "Independently review the documentation against the source material, audience needs and acceptance criteria, recording gaps and inaccuracies",
        ]),
        "localization" => Some([
            "Collect the source text, glossary, terminology decisions and locale conventions that constrain the translation",
            "Produce the localized deliverable that preserves meaning, product names, numbers, units and tone for the target locale",
            "Independently review the localization against the source text, glossary and acceptance criteria, recording deviations and mistranslations",
        ]),
        "product-planning" => Some([
            "Collect user, market and competitor evidence with citations, dates, amounts and confidence levels",
            "Turn the collected evidence into the planning deliverable with priorities, trade-offs, milestones and open questions",
            "Independently review the planning deliverable against the evidence, constraints and acceptance criteria, recording unsupported claims and risks",
        ]),
        "operations" => Some([
            "Collect the operations or incident timeline, alerts, logs, metrics and affected scope with references",
            "Analyze the timeline, separate confirmed causes from hypotheses and produce the operations deliverable with corrective actions",
            "Independently review the operations deliverable and corrective actions against the timeline and acceptance criteria, recording unverified claims and residual risks",
        ]),
        _ => None,
    }
}

fn recommend_from<'a>(templates: &'a [TeamTemplate], goal: &str) -> Option<&'a TeamTemplate> {
    let lower = goal.to_lowercase();
    let mut best: Option<(usize, usize, &TeamTemplate)> = None;
    for (index, template) in templates.iter().enumerate() {
        let mut score = 0usize;
        for tag in &template.tags {
            if !tag.is_empty() && lower.contains(&tag.to_lowercase()) {
                score += 3;
            }
        }
        for field in [&template.id, &template.name, &template.description] {
            // Only words of 4+ characters: shorter "filler" words ("and", "the", "for")
            // otherwise hand every template a point on nearly any goal and flip ties
            // toward whichever scenario template comes last in the catalog.
            for word in field
                .split(|c: char| !c.is_alphanumeric())
                .filter(|w| w.len() >= 4)
            {
                if lower.contains(&word.to_lowercase()) {
                    score += 1;
                }
            }
        }
        if score == 0 {
            continue;
        }
        let replace = match best {
            None => true,
            Some((best_score, best_index, _)) => {
                score > best_score || (score == best_score && index > best_index)
            }
        };
        if replace {
            best = Some((score, index, template));
        }
    }
    best.map(|(_, _, template)| template)
}

/// Deterministic Phase 1 software template recommendation (custom template tags/keywords win).
pub fn recommend_template(goal: &str) -> Option<TeamTemplate> {
    recommend_from(&builtin_templates(), goal).cloned()
}

pub fn recommend_in_catalog(templates: &[TeamTemplate], goal: &str) -> Option<TeamTemplate> {
    if let Some(found) = recommend_from(templates, goal) {
        return Some(found.clone());
    }
    // Built-in software hints as fallback when custom catalogs don't score.
    let lower = goal.to_lowercase();
    let software_hints = [
        "software",
        "feature",
        "bug",
        "fix",
        "refactor",
        "implement",
        "code",
        "test",
        "build",
        "api",
        "service",
        "cli",
        "web",
        "repo",
        "git",
        "实现",
        "修复",
        "重构",
        "测试",
        "代码",
        "功能",
        "项目",
        "接口",
        "服务",
    ];
    if software_hints.iter().any(|hint| lower.contains(hint)) {
        templates
            .iter()
            .find(|t| t.id == "software-delivery")
            .cloned()
    } else {
        None
    }
}

fn merge_template(
    merged: &mut Vec<TeamTemplate>,
    template: TeamTemplate,
) -> Result<(), String> {
    if merged
        .iter()
        .any(|existing| existing.id == template.id && existing.version == template.version)
    {
        if let Some(slot) = merged
            .iter_mut()
            .find(|existing| existing.id == template.id && existing.version == template.version)
        {
            *slot = template;
            return Ok(());
        }
    }
    merged.push(template);
    Ok(())
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct TemplateFile {
    id: String,
    version: i64,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    topology: Option<String>,
    #[serde(default)]
    max_concurrency: Option<i64>,
    #[serde(default)]
    max_attempts: Option<i64>,
    #[serde(default)]
    suggested_budget_cny: Option<f64>,
    #[serde(default)]
    auto_plan: Option<bool>,
    #[serde(default)]
    plan_strategy: Option<String>,
    roles: Vec<TemplateRoleFile>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct TemplateRoleFile {
    role: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    capabilities: Vec<String>,
}

fn parse_template_file(path: &Path, source: &str) -> Result<TeamTemplate, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("read template {}: {e}", path.display()))?;
    let parsed: TemplateFile = serde_json::from_str(&text)
        .map_err(|e| format!("invalid template {}: {e}", path.display()))?;
    if parsed.id.trim().is_empty() || parsed.id.len() > 64 {
        return Err(format!("template {}: id must be 1..=64 characters", path.display()));
    }
    if parsed.version <= 0 {
        return Err(format!("template {}: version must be positive", path.display()));
    }
    if parsed.roles.is_empty() {
        return Err(format!("template {}: roles must not be empty", path.display()));
    }
    let mut roles = Vec::new();
    for role in parsed.roles {
        if role.role.trim().is_empty() {
            return Err(format!("template {}: role name must not be empty", path.display()));
        }
        if roles.iter().any(|r: &TemplateRole| r.role == role.role) {
            return Err(format!(
                "template {}: duplicate role {:?}",
                path.display(),
                role.role
            ));
        }
        if role.capabilities.iter().any(|c| c.trim().is_empty()) {
            return Err(format!(
                "template {}: capabilities must be non-empty strings",
                path.display()
            ));
        }
        roles.push(TemplateRole {
            name: role.name.unwrap_or_else(|| role.role.clone()),
            role: role.role,
            capabilities: role.capabilities,
        });
    }
    let max_concurrency = parsed.max_concurrency.unwrap_or(3);
    let max_attempts = parsed.max_attempts.unwrap_or(3);
    if max_concurrency <= 0 || max_attempts <= 0 {
        return Err(format!("template {}: limits must be positive", path.display()));
    }
    let suggested_budget_cny = parsed.suggested_budget_cny.unwrap_or(50.0);
    if !suggested_budget_cny.is_finite() || suggested_budget_cny < 0.0 {
        return Err(format!(
            "template {}: suggestedBudgetCny must be non-negative",
            path.display()
        ));
    }
    let topology = parsed
        .topology
        .unwrap_or_else(|| "adaptiveHybrid".into());
    if topology.trim().is_empty() {
        return Err(format!("template {}: topology must not be empty", path.display()));
    }
    let plan_strategy = parsed
        .plan_strategy
        .unwrap_or_else(|| "software".into());
    if !matches!(plan_strategy.as_str(), "software" | "research") {
        return Err(format!(
            "template {}: planStrategy must be \"software\" or \"research\"",
            path.display()
        ));
    }
    Ok(TeamTemplate {
        name: parsed.name.unwrap_or_else(|| parsed.id.clone()),
        description: parsed.description.unwrap_or_default(),
        id: parsed.id,
        version: parsed.version,
        source: source.to_string(),
        tags: parsed.tags,
        topology,
        max_concurrency,
        max_attempts,
        suggested_budget_cny,
        auto_plan: parsed.auto_plan.unwrap_or(true),
        plan_strategy,
        roles,
    })
}

fn load_dir(
    merged: &mut Vec<TeamTemplate>,
    dir: &Path,
    source: &str,
) -> Result<(), String> {
    if !dir.is_dir() {
        return Ok(());
    }
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| format!("read template dir {}: {e}", dir.display()))?
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| path.extension().and_then(|e| e.to_str()) == Some("json"))
        .collect();
    files.sort();
    for path in files {
        let template = parse_template_file(&path, source)?;
        merge_template(merged, template)?;
    }
    Ok(())
}

/// Loads builtin → user (`<root>/templates/*.json`) → project
/// (`<projectRoot>/.tango/swarm-templates/*.json`). Later catalogs override same id+version.
pub fn load_catalog(
    root: &SwarmRoot,
    project_root: Option<&str>,
) -> Result<Vec<TeamTemplate>, String> {
    let mut merged = Vec::new();
    for template in builtin_templates() {
        merge_template(&mut merged, template)?;
    }
    load_dir(&mut merged, &root.path().join("templates"), "user")?;
    if let Some(project) = project_root {
        let project_path = PathBuf::from(project);
        load_dir(
            &mut merged,
            &project_path.join(".tango").join("swarm-templates"),
            "project",
        )?;
    }
    Ok(merged)
}

pub fn get_template_from(
    templates: &[TeamTemplate],
    id: &str,
    version: Option<i64>,
) -> Option<TeamTemplate> {
    if let Some(version) = version {
        return templates
            .iter()
            .rev()
            .find(|t| t.id == id && t.version == version)
            .cloned();
    }
    templates
        .iter()
        .enumerate()
        .filter(|(_, t)| t.id == id)
        .max_by_key(|(index, t)| (t.version, *index))
        .map(|(_, t)| t.clone())
}

pub fn role_json(role: &TemplateRole) -> Value {
    json!({
        "role": role.role,
        "name": role.name,
        "capabilities": role.capabilities,
    })
}

pub fn template_json(template: &TeamTemplate) -> Value {
    json!({
        "id": template.id,
        "version": template.version,
        "source": template.source,
        "name": template.name,
        "description": template.description,
        "tags": template.tags,
        "topology": template.topology,
        "maxConcurrency": template.max_concurrency,
        "maxAttempts": template.max_attempts,
        "suggestedBudgetCny": template.suggested_budget_cny,
        "autoPlan": template.auto_plan,
        "planStrategy": template.plan_strategy,
        "roles": template.roles.iter().map(role_json).collect::<Vec<_>>(),
    })
}

pub fn export_template(templates: &[TeamTemplate], id: &str, version: Option<i64>) -> Result<Value, String> {
    let template = get_template_from(templates, id, version)
        .ok_or_else(|| format!("template {id} not found"))?;
    Ok(json!({
        "template": template_json(&template),
        "exportedAtMs": crate::util::now_ms(),
        "metadataOnly": true,
    }))
}

/// Imports a sanitized template document into `<root>/templates` after the
/// same deny-unknown-fields validation used for project/user files; permission
/// expansion fields are rejected and never written.
pub fn import_template(root: &SwarmRoot, value: &Value) -> Result<TeamTemplate, String> {
    let mut normalized = value.clone();
    if let Some(map) = normalized.as_object_mut() {
        map.remove("source");
        map.remove("exportedAtMs");
    }
    let text = serde_json::to_string(&normalized).map_err(|e| e.to_string())?;
    let parsed: TemplateFile = serde_json::from_str(&text)
        .map_err(|e| format!("invalid template document: {e}"))?;
    if parsed.id.trim().is_empty() || parsed.id.len() > 64 || !parsed.id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')) {
        return Err("template id must be 1..=64 safe characters".into());
    }
    if parsed.version <= 0 || parsed.roles.is_empty() {
        return Err("template requires positive version and roles".into());
    }
    // Reuse file parser validation by writing to a temporary JSON then loading.
    let dir = root.path().join("templates");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let _ = crate::paths::restrict_root_permissions(&dir);
    let final_path = dir.join(format!("{}-v{}.json", parsed.id, parsed.version));
    let tmp_path = dir.join(format!(".tmp-{}-{}", parsed.id, crate::util::uuid_v4()));
    std::fs::write(&tmp_path, serde_json::to_vec_pretty(&normalized).unwrap_or_default())
        .map_err(|e| e.to_string())?;
    let _ = crate::paths::restrict_file_permissions(&tmp_path, 0o600);
    let template = parse_template_file(&tmp_path, "user")?;
    std::fs::rename(&tmp_path, &final_path).map_err(|e| e.to_string())?;
    Ok(template)
}

pub fn list_json(templates: &[TeamTemplate]) -> Value {
    json!({
        "templates": templates.iter().map(template_json).collect::<Vec<_>>()
    })
}

#[cfg(test)]
mod scenario_steps_tests {
    use super::scenario_steps;

    /// Every template with `planStrategy: "research"` must declare its own three
    /// scenario-specific step descriptions, and they must be pairwise distinct.
    #[test]
    fn research_strategy_scenarios_declare_distinct_steps() {
        const SCENARIO_IDS: [&str; 5] = [
            "research-analysis",
            "documentation",
            "localization",
            "product-planning",
            "operations",
        ];
        let mut seen = std::collections::BTreeSet::new();
        for id in SCENARIO_IDS {
            let steps = scenario_steps(id).unwrap_or_else(|| panic!("{id} must define steps"));
            assert_eq!(steps.len(), 3, "{id}");
            for step in steps {
                assert!(!step.trim().is_empty(), "{id} has an empty step description");
            }
            assert!(
                seen.insert(steps.join("\u{1}")),
                "{id} step descriptions duplicate another scenario"
            );
        }
        assert_eq!(seen.len(), SCENARIO_IDS.len());
    }

    #[test]
    fn non_research_ids_have_no_scenario_steps() {
        for id in ["software-delivery", "unknown-template", ""] {
            assert!(scenario_steps(id).is_none(), "{id} must not define steps");
        }
    }

    /// Scenario goals must each select their own template while coding goals keep
    /// selecting software-delivery — checked at the scorer level so a bad tag can
    /// never leak into the RPC behavior.
    #[test]
    fn scenario_matching_is_distinct_and_never_steals_coding_goals() {
        let catalog = super::builtin_templates();
        let cases = [
            (
                "write the operator manual and documentation for the new dashboard",
                "documentation",
            ),
            (
                "translate the onboarding emails into German for localization",
                "localization",
            ),
            (
                "draft the Q1 product roadmap and requirements planning",
                "product-planning",
            ),
            (
                "incident postmortem for the payment outage operations review",
                "operations",
            ),
            (
                "competitive market analysis for a developer tool",
                "research-analysis",
            ),
            (
                "fix the checkout bug and refactor the billing module",
                "software-delivery",
            ),
            ("add a feature and test it", "software-delivery"),
        ];
        for (goal, expected) in cases {
            let selected = super::recommend_in_catalog(&catalog, goal)
                .unwrap_or_else(|| panic!("no template matched {goal:?}"));
            assert_eq!(
                selected.id, expected,
                "goal {goal:?} selected {}",
                selected.id
            );
        }
    }
}
