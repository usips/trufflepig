//! Which uses of `b` could refer to `A::b` at all, from `A`'s own definitions of it.
use crate::{index_error::Result, search::qualified_name::QualifiedName};
use rusqlite::Connection;

/// The languages and kinds of the definitions a qualified name matches.
#[derive(Default)]
pub(super) struct OwnerReach {
    /// Without a definition nothing is ruled out.
    languages: Vec<Box<str>>,
    /// Every definition is a PHP method or function.
    php_callables: bool,
}

impl OwnerReach {
    pub(super) fn load(conn: &Connection, name: &QualifiedName) -> Result<Self> {
        let mut statement = conn.prepare_cached(
            "SELECT f.path,d.container,f.language,d.kind
             FROM definitions d JOIN files f ON f.id=d.file_id WHERE d.name=?1",
        )?;
        let mut rows = statement.query([&name.name])?;
        let mut reach = Self {
            languages: Vec::new(),
            php_callables: true,
        };
        while let Some(row) = rows.next()? {
            let container = row.get_ref(1)?.as_str_or_null()?;
            if name.matches(row.get_ref(0)?.as_str()?, container).is_none() {
                continue;
            }
            let (language, kind) = (row.get_ref(2)?.as_str()?, row.get_ref(3)?.as_str()?);
            reach.php_callables &= language == "php" && matches!(kind, "method" | "function");
            if !reach.languages.iter().any(|known| **known == *language) {
                reach.languages.push(language.into());
            }
        }
        Ok(reach)
    }

    /// Whether a use with `role` in a file of `language` may refer to one of the definitions.
    pub(super) fn admits(&self, language: &str, role: &str) -> bool {
        if self.languages.is_empty() {
            return true;
        }
        // PHP keeps methods apart from properties, constants and types.
        if self.php_callables && language == "php" && matches!(role, "read" | "type") {
            return false;
        }
        self.languages
            .iter()
            .any(|defined| share_names(defined, language))
    }
}

/// Whether code in one language can name the other's definitions.
fn share_names(defined: &str, used: &str) -> bool {
    let script = |language| matches!(language, "typescript" | "javascript");
    // Text files have uses only where a resolver read them, as in XenForo metadata.
    defined == used || used == "text" || script(defined) && script(used)
}
