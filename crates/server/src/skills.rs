//! Skills: named instructions Shepherd loads when a request calls for them.
//!
//! Shepherd's instructions only list each skill's name and one-line
//! description; the text itself is fetched with the `use_skill` tool at the
//! moment it is needed. A conversation that never reviews a diff never
//! carries the reviewing instructions — which is what keeps a long-running
//! orchestrator's context small.
//!
//! A few skills ship with the server. The owner can change them, turn them
//! off, and add their own; only what differs from the shipped text is
//! stored, so an untouched skill follows the server's version.

use crate::app::app;
use crate::http::{Api, ApiError, param};
use crate::store::{self, SkillRow};
use salvo::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::RwLock;

const MAX_SKILLS: usize = 100;
const MAX_NAME: usize = 48;
const MAX_DESCRIPTION: usize = 200;
const MAX_BODY: usize = 32 * 1024;

struct Shipped {
    name: &'static str,
    description: &'static str,
    body: &'static str,
}

/// The shipped skills. Two kinds: how Shepherd works (`../skills/`), and how
/// the product works (`docs/guide/`). The guides are the one copy of that
/// documentation: the README and the docs link to them, and Shepherd reads
/// them here, so a guide's file name is its skill's name.
const SHIPPED: &[Shipped] = &[
    Shipped {
        name: "dev-containers",
        description: "How a dev container joins as a worker at every start with a join key; use it when the user wants a container or rebuilt machine to add itself.",
        body: include_str!("../../../docs/guide/dev-containers.md"),
    },
    Shipped {
        name: "port-forwarding",
        description: "How a port of a worker's machine is opened as localhost on another machine, with a worker or the forwarding script; use it when the user wants to look at what runs on a worker.",
        body: include_str!("../../../docs/guide/port-forwarding.md"),
    },
    Shipped {
        name: "projects",
        description: "What projects are and how to add, change or remove one; use it when the user asks about projects or wants one added.",
        body: include_str!("../../../docs/guide/projects.md"),
    },
    Shipped {
        name: "routines",
        description: "How routines keep prompts and run them on a schedule; use it when the user wants a prompt kept or work that repeats.",
        body: include_str!("../../../docs/guide/routines.md"),
    },
    Shipped {
        name: "secrets",
        description: "How the keys and passwords of projects are kept, shared, unlocked and given to agents; use it when the user asks about credentials, .env files or secrets that are locked.",
        body: include_str!("../../../docs/guide/secrets.md"),
    },
    Shipped {
        name: "workers",
        description: "How to add a machine as a worker, sign its agent in and look after it; use it when the user asks about workers or setting up a machine.",
        body: include_str!("../../../docs/guide/workers.md"),
    },
    Shipped {
        name: "delegate",
        description: "How to hand work to a coding session; use it whenever you start a session or give one new work.",
        body: include_str!("../skills/delegate.md"),
    },
    Shipped {
        name: "overview",
        description: "How to sum up what runs across the user's projects; use it when they ask for status or an overview.",
        body: include_str!("../skills/overview.md"),
    },
    Shipped {
        name: "parallel",
        description: "How to split work over sessions that run side by side; use it when a request has independent parts.",
        body: include_str!("../skills/parallel.md"),
    },
    Shipped {
        name: "review",
        description: "How to check and report what a session changed; use it when the user wants a session's work reviewed.",
        body: include_str!("../skills/review.md"),
    },
    Shipped {
        name: "ship",
        description: "How to get a session's work committed, merged or opened as a pull request; use it when the user wants work shipped.",
        body: include_str!("../skills/ship.md"),
    },
];

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub body: String,
    pub enabled: bool,
    /// Ships with the server.
    pub builtin: bool,
    /// A shipped skill whose text the owner changed.
    pub modified: bool,
}

fn shipped(name: &str) -> Option<&'static Shipped> {
    SHIPPED.iter().find(|s| s.name == name)
}

/// The shipped skills with the stored rows laid over them, by name.
fn merge(rows: Vec<SkillRow>) -> Vec<Skill> {
    let mut skills: Vec<Skill> = SHIPPED
        .iter()
        .map(|s| Skill { name: s.name.into(), description: s.description.into(), body: s.body.trim().into(), enabled: true, builtin: true, modified: false })
        .collect();
    for row in rows {
        match skills.iter_mut().find(|s| s.name == row.name) {
            Some(skill) => {
                skill.enabled = row.enabled;
                skill.modified = row.description.is_some() || row.body.is_some();
                if let Some(description) = row.description {
                    skill.description = description;
                }
                if let Some(body) = row.body {
                    skill.body = body;
                }
            }
            // A row without text for a skill that no longer ships is nothing.
            None => {
                if let (Some(description), Some(body)) = (row.description, row.body) {
                    skills.push(Skill { name: row.name, description, body, enabled: row.enabled, builtin: false, modified: false });
                }
            }
        }
    }
    skills.sort_by(|a, b| a.name.cmp(&b.name));
    skills
}

/// Lower-case words joined by dashes: usable in a sentence and in a URL.
/// A description is one sentence: Shepherd reads every description in every
/// model call, so each says what the skill is about and when to use it, and
/// nothing more. A full stop followed by a new capitalised sentence is the
/// tell; abbreviations such as "e.g. this" pass.
pub fn one_sentence(text: &str) -> bool {
    let chars: Vec<char> = text.trim().chars().collect();
    !chars.windows(3).any(|w| matches!(w[0], '.' | '!' | '?') && w[1] == ' ' && w[2].is_uppercase())
}

pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME
        && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !name.starts_with('-')
        && !name.ends_with('-')
}

/// The skills, kept in memory: they are read every time an agent attaches.
pub struct Skills {
    list: RwLock<Vec<Skill>>,
}

impl Skills {
    pub fn new(rows: Vec<SkillRow>) -> Skills {
        Skills { list: RwLock::new(merge(rows)) }
    }

    pub fn all(&self) -> Vec<Skill> {
        self.list.read().unwrap().clone()
    }

    pub fn get(&self, name: &str) -> Option<Skill> {
        self.list.read().unwrap().iter().find(|s| s.name == name).cloned()
    }

    /// The part of Shepherd's instructions that says which skills exist.
    pub fn index(&self) -> String {
        let list = self.list.read().unwrap();
        list.iter().filter(|s| s.enabled).map(|s| format!("- {}: {}", s.name, s.description)).collect::<Vec<_>>().join("\n")
    }

    async fn reload(&self) -> Result<(), ApiError> {
        let rows = app().hub.db.read(store::skill_all).await.map_err(ApiError::internal)?;
        *self.list.write().unwrap() = merge(rows);
        // Conversations that are open get the new list with their next message.
        app().hub.refresh_orchestrators();
        Ok(())
    }
}

#[derive(Deserialize)]
struct Save {
    #[serde(default)]
    description: String,
    #[serde(default)]
    body: String,
    #[serde(default = "yes")]
    enabled: bool,
}

fn yes() -> bool {
    true
}

async fn list(_req: &mut Request) -> Api {
    Ok(json!({"skills": app().skills.all()}))
}
crate::endpoint!(list_handler => list);

/// `PUT /api/skills/{name}` — create a skill or change one.
async fn save(req: &mut Request) -> Api {
    let name = param(req, "name")?;
    let input: Save = req.parse_json_with_max_size(MAX_BODY * 3).await.map_err(|e| ApiError::bad(format!("invalid request body: {e}")))?;
    if !valid_name(&name) {
        return Err(ApiError::bad("a skill's name is lower-case letters, digits and dashes, such as release-notes"));
    }
    let description: String = input.description.split_whitespace().collect::<Vec<_>>().join(" ");
    let text = input.body.replace("\r\n", "\n").trim().to_owned();
    if description.is_empty() || description.chars().count() > MAX_DESCRIPTION || !one_sentence(&description) {
        return Err(ApiError::bad(format!(
            "describe the skill in one simple sentence of at most {MAX_DESCRIPTION} characters: what it is about and when to use it"
        )));
    }
    if text.is_empty() || text.len() > MAX_BODY {
        return Err(ApiError::bad(format!("the instructions are empty or longer than {} kB", MAX_BODY / 1024)));
    }
    let skills = &app().skills;
    if skills.get(&name).is_none() && skills.all().len() >= MAX_SKILLS {
        return Err(ApiError::bad("there are too many skills; remove one first"));
    }
    // A shipped skill only stores what differs from the shipped text.
    let stock = shipped(&name);
    let row = SkillRow {
        name: name.clone(),
        description: Some(description).filter(|d| stock.is_none_or(|s| s.description != d)),
        body: Some(text).filter(|b| stock.is_none_or(|s| s.body.trim() != b)),
        enabled: input.enabled,
    };
    let unchanged = stock.is_some() && row.description.is_none() && row.body.is_none() && row.enabled;
    let detail = name.clone();
    app()
        .hub
        .db
        .write(move |c| {
            if unchanged {
                store::skill_delete(c, &row.name)?;
            } else {
                store::skill_upsert(c, &row)?;
            }
            store::audit(c, "owner", "skill.saved", &detail)
        })
        .await
        .map_err(ApiError::internal)?;
    skills.reload().await?;
    Ok(json!({"skill": skills.get(&name)}))
}
crate::endpoint!(save_handler => save);

/// `DELETE /api/skills/{name}` — remove a skill; a shipped one returns to
/// its shipped text instead.
async fn remove(req: &mut Request) -> Api {
    let name = param(req, "name")?;
    let skills = &app().skills;
    if skills.get(&name).is_none() {
        return Err(ApiError::not_found("unknown skill"));
    }
    let detail = name.clone();
    app()
        .hub
        .db
        .write(move |c| {
            store::skill_delete(c, &detail)?;
            store::audit(c, "owner", "skill.removed", &detail)
        })
        .await
        .map_err(ApiError::internal)?;
    skills.reload().await?;
    Ok(json!({"skill": skills.get(&name)}))
}
crate::endpoint!(remove_handler => remove);

#[cfg(test)]
mod tests {
    use super::*;

    fn row(name: &str, description: Option<&str>, body: Option<&str>, enabled: bool) -> SkillRow {
        SkillRow { name: name.into(), description: description.map(str::to_owned), body: body.map(str::to_owned), enabled }
    }

    #[test]
    fn shipped_skills_are_well_formed() {
        assert!(SHIPPED.len() >= 4);
        for skill in SHIPPED {
            assert!(valid_name(skill.name), "{}", skill.name);
            assert!(!skill.description.contains('\n') && skill.description.len() <= MAX_DESCRIPTION, "{}", skill.name);
            // What it is about and when to use it, in one sentence.
            assert!(one_sentence(skill.description) && skill.description.contains("use it when"), "{}", skill.name);
            assert!(skill.body.trim().len() > 100 && skill.body.len() < 4000, "{}: skills are short", skill.name);
        }
        let names: std::collections::HashSet<_> = SHIPPED.iter().map(|s| s.name).collect();
        assert_eq!(names.len(), SHIPPED.len());
    }

    #[test]
    fn guides_link_to_skills() {
        // A guide names another as `[name](name.md)`: a link on GitHub, and
        // for Shepherd the name of the skill to load.
        for skill in SHIPPED {
            for link in skill.body.split("](").skip(1) {
                let target = link.split(')').next().unwrap();
                if let Some(name) = target.strip_suffix(".md") {
                    assert!(shipped(name).is_some(), "{} links to {target}, which is not a shipped skill", skill.name);
                }
            }
        }
    }

    #[test]
    fn stored_rows_lie_over_the_shipped_skills() {
        let skills = merge(vec![
            row("review", None, Some("Look twice."), true),
            row("ship", None, None, false),
            row("release-notes", Some("Write release notes."), Some("Group by kind."), true),
            row("gone", None, None, true),
        ]);
        let get = |name: &str| skills.iter().find(|s| s.name == name).cloned();
        let review = get("review").unwrap();
        assert_eq!((review.body.as_str(), review.builtin, review.modified), ("Look twice.", true, true));
        assert_eq!(review.description, shipped("review").unwrap().description, "an unchanged field stays as shipped");
        let ship = get("ship").unwrap();
        assert!(!ship.enabled && !ship.modified && ship.body.starts_with("Use this when"));
        let own = get("release-notes").unwrap();
        assert!(!own.builtin && own.enabled);
        assert!(get("gone").is_none());
        assert!(get("delegate").unwrap().enabled);

        let store = Skills::new(vec![row("ship", None, None, false)]);
        let index = store.index();
        assert!(index.contains("- delegate: How to hand work") && !index.contains("- ship:"), "{index}");
    }

    #[test]
    fn descriptions_are_one_sentence() {
        assert!(one_sentence("How to write release notes; use it when the user asks for them."));
        assert!(one_sentence("Checks e.g. the tests; use it when asked."));
        assert!(!one_sentence("Writes release notes. Use it when asked."));
        assert!(!one_sentence("Done! Now what?"));
    }

    #[test]
    fn names() {
        for good in ["review", "release-notes", "a1"] {
            assert!(valid_name(good), "{good}");
        }
        for bad in ["", "Review", "two words", "-x", "x-", "a/b", "é", &"x".repeat(49)] {
            assert!(!valid_name(bad), "{bad}");
        }
    }
}
