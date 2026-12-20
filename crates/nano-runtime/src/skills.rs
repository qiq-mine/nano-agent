//! Progressive disclosure of skill metadata.

use std::sync::Arc;

use async_trait::async_trait;
use nano_types::Result;

use crate::backend::Backend;
use crate::middleware::{HarnessContext, Middleware, ModelCallRequest};

/// Skill metadata extracted from `SKILL.md` frontmatter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkillMeta {
    /// Skill name.
    pub name: String,
    /// Skill description.
    pub description: String,
    /// Path to the skill file.
    pub path: String,
}

/// Injects skill names, descriptions, and paths without full bodies.
#[derive(Clone)]
pub struct SkillsMiddleware {
    backend: Arc<dyn Backend>,
    dirs: Vec<String>,
}

impl SkillsMiddleware {
    /// Creates skills middleware for the given directories.
    pub fn new(backend: Arc<dyn Backend>, dirs: Vec<String>) -> Self {
        Self { backend, dirs }
    }
}

#[async_trait]
impl Middleware for SkillsMiddleware {
    fn name(&self) -> &str {
        "skills"
    }

    async fn before_model(
        &self,
        _ctx: &HarnessContext<'_>,
        req: &mut ModelCallRequest,
    ) -> Result<()> {
        let mut skills = Vec::new();
        for dir in &self.dirs {
            let pattern = format!("{}/*/SKILL.md", dir.trim_end_matches('/'));
            let paths = self.backend.glob(&pattern, dir).await.unwrap_or_default();
            for path in paths {
                if let Ok(result) = self.backend.read(&path, 0, 40).await {
                    skills.push(parse_skill_meta(&path, &result.content));
                }
            }
        }
        if !skills.is_empty() {
            let listing = skills
                .iter()
                .map(|skill| format!("- {} — {} ({})", skill.name, skill.description, skill.path))
                .collect::<Vec<_>>()
                .join("\n");
            req.system_prompts.push(format!(
                "Available skills (read the SKILL.md path for full instructions):\n{listing}"
            ));
        }
        Ok(())
    }
}

fn parse_skill_meta(path: &str, content: &str) -> SkillMeta {
    let mut name = path.to_owned();
    let mut description = String::new();
    let mut in_frontmatter = false;
    for line in content.lines() {
        if line.trim() == "---" {
            if in_frontmatter {
                break;
            }
            in_frontmatter = true;
            continue;
        }
        if !in_frontmatter {
            continue;
        }
        if let Some(value) = line.strip_prefix("name:") {
            name = value.trim().to_owned();
        } else if let Some(value) = line.strip_prefix("description:") {
            description = value.trim().to_owned();
        }
    }
    SkillMeta {
        name,
        description,
        path: path.to_owned(),
    }
}
