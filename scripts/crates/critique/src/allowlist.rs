//! This machine's family allowlist: per repository, the model families its
//! content may go to, and whether that content may be code and its history. A
//! repository GitHub says is public is not held to it, and that is read from
//! GitHub, never from this file.

use crate::error::ShapeError;
use crate::fields::Fields;
use model_gateway::json::{self, Object, Value};
use model_gateway::timestamps;

/// The families an allowlist entry may name: every family a client serves.
pub use crate::family::ALLOWLIST_FAMILIES;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// The families this entry names that a client serves: the only ones a critic may come from.
    pub families: Vec<String>,
    /// The names the entry holds that no client of this runner serves (the gateway's own families, or a misspelling).
    /// They allow no critic; they are kept so a rewrite of the file does not drop what the gateway reads, and
    /// `prepare` lists them.
    pub unrouted: Vec<String>,
    /// Whether the repository may send code, not only documents. An entry recorded before the permission existed reads as false.
    pub code: bool,
    /// Whether the repository may send its history. An entry recorded before the permission existed reads as false.
    pub history: bool,
    pub updated_at: String,
}

/// The allowlist, keyed by `<host>/<owner>/<repo>`, in the order JavaScript enumerates its keys.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Allowlist {
    pub repositories: Vec<(String, Entry)>,
}

impl Allowlist {
    pub fn get(&self, key: &str) -> Option<&Entry> {
        self.repositories.iter().find(|(name, _)| name == key).map(|(_, entry)| entry)
    }

    /// The allowlist with the key's entry set: in place when the key is there, else last.
    pub fn with_entry(&self, key: &str, entry: Entry) -> Allowlist {
        let mut repositories = self.repositories.clone();
        match repositories.iter_mut().find(|(name, _)| name == key) {
            Some(slot) => slot.1 = entry,
            None => repositories.push((key.to_string(), entry)),
        }
        Allowlist { repositories }
    }

    /// The file's text: `JSON.stringify(allowlist, null, 2)` and a newline.
    pub fn to_text(&self) -> String {
        let mut repositories = Object::new();
        for (key, entry) in &self.repositories {
            let families = Value::Arr(entry.families.iter().chain(&entry.unrouted).map(|family| Value::str(family)).collect());
            let mut fields = vec![("code", Value::Bool(entry.code)), ("families", families), ("history", Value::Bool(entry.history))];
            fields.push(("updated_at", Value::str(&entry.updated_at)));
            repositories.set(key, json::object(fields));
        }
        let file = json::object(vec![("version", Value::Num(1.0)), ("repositories", Value::Obj(repositories))]);
        format!("{}\n", json::pretty(&file))
    }
}

/// Reads the allowlist file. The model gateway reads the same file and takes any family name, so a name no client of
/// this runner serves is kept in the entry's `unrouted`, not refused; wrong types and bad JSON still are. A `public` flag an older
/// `allow` recorded is ignored, and dropped the next time the file is written.
pub fn parse_allowlist(text: &str) -> Result<Allowlist, ShapeError> {
    let value = json::parse(text).map_err(ShapeError)?;
    let file = Fields::of(&value, "")?;
    let repositories = file.entries("repositories", |entry, _| {
        let (families, unrouted) = entry.split_list("families", &ALLOWLIST_FAMILIES)?;
        Ok(Entry {
            code: if entry.has("code") { entry.boolean("code")? } else { false },
            families,
            unrouted,
            history: if entry.has("history") { entry.boolean("history")? } else { false },
            updated_at: entry.string("updated_at")?,
        })
    })?;
    file.literal("version", 1.0)?;
    Ok(Allowlist { repositories })
}

/// An entry's `updated_at`: the instant, as `Date.prototype.toISOString` words it.
pub fn instant(now_ms: i64) -> String {
    timestamps::to_iso(now_ms)
}
