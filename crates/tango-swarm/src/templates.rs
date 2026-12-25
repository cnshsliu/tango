//! Built-in Phase 1 software-engineering team templates.
//!
//! Templates are declarative presets only: they suggest topology, limits, roles and the initial
//! software DAG, but never override explicit user parameters, permissions, hard budgets or
//! autonomy. The selected template id/version is persisted on the Swarm and emitted as an event.

use serde_json::{json, Value};

#[derive(Debug, Clone)]
pub struct TemplateRole {
    pub role: &'static str,
    pub name: &'static str,
    pub capabilities: &'static [&'static str],
}

#[derive(Debug, Clone)]
pub struct TeamTemplate {
    pub id: &'static str,
    pub version: i64,
    pub source: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub tags: &'static [&'static str],
    pub topology: &'static str,
    pub max_concurrency: i64,
    pub max_attempts: i64,
    pub suggested_budget_cny: f64,
    pub auto_plan: bool,
    pub roles: &'static [TemplateRole],
}

const SOFTWARE_ROLES: &[TemplateRole] = &[
    TemplateRole {
        role: "implementer",
        name: "implementer",
        capabilities: &["code"],
    },
    TemplateRole {
        role: "tester",
        name: "tester",
        capabilities: &["test"],
    },
    TemplateRole {
        role: "reviewer",
        name: "reviewer",
        capabilities: &["review"],
    },
];

pub const SOFTWARE_DELIVERY: TeamTemplate = TeamTemplate {
    id: "software-delivery",
    version: 1,
    source: "builtin",
    name: "Software delivery team",
    description: "Implementer + tester + independent reviewer with a plan → review → verify → integrate DAG.",
    tags: &["software", "coding", "feature", "bugfix", "refactor", "delivery"],
    topology: "adaptiveHybrid",
    max_concurrency: 3,
    max_attempts: 3,
    suggested_budget_cny: 50.0,
    auto_plan: true,
    roles: SOFTWARE_ROLES,
};

pub fn builtin_templates() -> Vec<&'static TeamTemplate> {
    vec![&SOFTWARE_DELIVERY]
}

pub fn get_template(id: &str) -> Option<&'static TeamTemplate> {
    builtin_templates().into_iter().find(|t| t.id == id)
}

/// Deterministic template recommendation for Phase 1 software-engineering goals.
pub fn recommend_template(goal: &str) -> Option<&'static TeamTemplate> {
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
        Some(&SOFTWARE_DELIVERY)
    } else {
        None
    }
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
        "roles": template.roles.iter().map(role_json).collect::<Vec<_>>(),
    })
}

pub fn list_json() -> Value {
    json!({
        "templates": builtin_templates().iter().map(|t| template_json(t)).collect::<Vec<_>>()
    })
}
