use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::model::matches_request;
use crate::{
    LockFile, PackageRegistry, PqtyError, Registry, TlpdbIndex, normalize_runfile, require_runtime,
    validate_tds_path,
};

/// Schema identifying resolved, snapshot-bound language declarations.
pub const LANGUAGES_SCHEMA: &str = "pqty.languages/v1";

/// An uninterpreted extension to a TeX Live `AddHyphen` declaration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LanguageAttribute {
    /// Registry field name, such as `luaspecial`.
    pub name: String,
    /// Registry value. pqty never executes or interprets it.
    pub value: String,
}

/// Engine-neutral hyphenation metadata retained from `AddHyphen`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HyphenationDeclaration {
    /// Canonical, case-sensitive language name.
    pub name: String,
    /// Case-sensitive language synonyms, sorted without duplicates.
    pub synonyms: Vec<String>,
    /// Pattern loader filename; a normalized TDS path in a language manifest.
    pub loader: String,
    /// Pattern data filenames, in declaration order; exact TDS paths after resolution.
    pub patterns: Vec<String>,
    /// Exception data filenames, in declaration order; exact TDS paths after resolution.
    pub exceptions: Vec<String>,
    /// Declared minimum characters before a hyphenation point.
    pub left_hyphen_min: u8,
    /// Declared minimum characters after a hyphenation point.
    pub right_hyphen_min: u8,
    /// Additional registry metadata for the consuming engine to interpret.
    pub attributes: Vec<LanguageAttribute>,
}

/// A declaration and the registry provider that published it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolvedLanguage {
    /// Provider declaring the language (file owners may include dependencies).
    pub provider: String,
    /// Metadata with every declared file resolved to an exact TDS path.
    pub declaration: HyphenationDeclaration,
}

/// Language metadata resolved against one exact registry snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LanguageManifest {
    /// Artifact schema, currently [`LANGUAGES_SCHEMA`].
    pub schema: String,
    /// Registry provenance, including its exact metadata digest.
    pub registry: Registry,
    /// Unique requested declarations, sorted by canonical name and provider.
    pub languages: Vec<ResolvedLanguage>,
}

impl HyphenationDeclaration {
    pub(crate) fn validate(&self) -> Result<(), PqtyError> {
        validate_language_name(&self.name)?;
        let mut names = BTreeSet::new();
        for synonym in &self.synonyms {
            validate_language_name(synonym)?;
            if !names.insert(synonym) {
                return Err(PqtyError::usage("repeated language synonym"));
            }
        }
        validate_tds_path(&self.loader, "language loader")?;
        for paths in [&self.patterns, &self.exceptions] {
            let mut unique = BTreeSet::new();
            for path in paths {
                validate_tds_path(path, "language data")?;
                if !unique.insert(path) {
                    return Err(PqtyError::usage("repeated language data path"));
                }
            }
        }
        let mut attributes = BTreeSet::new();
        for attribute in &self.attributes {
            if attribute.name.is_empty()
                || !attribute
                    .name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_')
                || !attributes.insert(&attribute.name)
                || attribute.value.chars().any(char::is_control)
            {
                return Err(PqtyError::usage("invalid language attribute"));
            }
        }
        Ok(())
    }

    fn names(&self) -> impl Iterator<Item = &String> {
        std::iter::once(&self.name).chain(self.synonyms.iter().filter(|name| **name != self.name))
    }

    fn files(&self) -> impl Iterator<Item = &String> {
        std::iter::once(&self.loader)
            .chain(&self.patterns)
            .chain(&self.exceptions)
    }

    /// The declaration with every file name replaced by what `path` finds.
    fn with_paths(
        &self,
        path: impl Fn(&String) -> Result<String, PqtyError>,
    ) -> Result<Self, PqtyError> {
        Ok(Self {
            loader: path(&self.loader)?,
            patterns: self.patterns.iter().map(&path).collect::<Result<_, _>>()?,
            exceptions: self
                .exceptions
                .iter()
                .map(&path)
                .collect::<Result<_, _>>()?,
            ..self.clone()
        })
    }
}

// Project only declarations backed by the already locked runtime files. No
// registry reads or downloads are needed when an exact lock is replayed offline.
pub(crate) fn locked_languages(lock: &LockFile) -> Result<Vec<ResolvedLanguage>, PqtyError> {
    let files = lock
        .closure
        .iter()
        .flat_map(|entry| &entry.files)
        .collect::<Vec<_>>();
    let paths = |request: &str| {
        let request = normalize_runfile(request).1;
        files
            .iter()
            .filter(|file| matches_request(&file.tds_path, &request))
            .map(|file| &file.tds_path)
            .collect::<Vec<_>>()
    };
    let mut languages = BTreeMap::new();
    let mut names = BTreeSet::new();
    for entry in &lock.closure {
        for declaration in &entry.hyphenation {
            declaration.validate()?;
            if declaration.files().any(|file| paths(file).is_empty()) {
                // A declaration alone does not authorize adding another package.
                // Only complete installed languages are enabled by the consumer.
                continue;
            }
            let declaration = declaration.with_paths(|file| match paths(file).as_slice() {
                [path] => Ok((*path).clone()),
                _ => Err(PqtyError::usage(format!(
                    "locked language file is ambiguous: {file}"
                ))),
            })?;
            for name in declaration.names() {
                if !names.insert(name.clone()) {
                    return Err(PqtyError::usage(format!(
                        "locked language name is ambiguous: {name}"
                    )));
                }
            }
            languages.insert(
                (declaration.name.clone(), entry.provider.clone()),
                ResolvedLanguage {
                    provider: entry.provider.clone(),
                    declaration,
                },
            );
        }
    }
    Ok(languages.into_values().collect())
}

impl LanguageManifest {
    /// Verify every declaration, path, and registry record against an index.
    ///
    /// # Errors
    /// Returns an error for an unsupported schema, changed metadata, ambiguous
    /// declarations, incomplete files, or a different registry snapshot.
    pub fn validate(&self, index: &TlpdbIndex) -> Result<(), PqtyError> {
        if self.schema != LANGUAGES_SCHEMA {
            return Err(PqtyError::usage("unsupported language manifest schema"));
        }
        let names = self
            .languages
            .iter()
            .map(|language| language.declaration.name.clone())
            .collect::<Vec<_>>();
        if *self != index.resolve_languages(&names)? {
            return Err(PqtyError::usage(
                "language manifest differs from its registry snapshot",
            ));
        }
        Ok(())
    }

    /// Exact loader, pattern, and exception paths required by these languages.
    #[must_use]
    pub fn runtime_files(&self) -> Vec<String> {
        self.languages
            .iter()
            .flat_map(|language| language.declaration.files().cloned())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    pub(crate) fn providers(&self) -> impl Iterator<Item = String> {
        self.languages
            .iter()
            .map(|language| language.provider.clone())
    }
}

impl TlpdbIndex {
    /// Resolve explicit language names or synonyms without guessing Babel options.
    ///
    /// Empty requests produce an empty manifest. This checks declared files and
    /// ownership, not whether an engine can activate the language's patterns.
    ///
    /// # Errors
    /// Returns an error for absent or ambiguous names, files, or file owners.
    pub fn resolve_languages(&self, names: &[String]) -> Result<LanguageManifest, PqtyError> {
        let mut declarations = BTreeMap::<&str, Vec<_>>::new();
        if !names.is_empty() {
            for (provider, package) in &self.packages {
                for declaration in &package.hyphenation {
                    for name in declaration.names() {
                        declarations
                            .entry(name)
                            .or_default()
                            .push((provider, declaration));
                    }
                }
            }
        }
        let mut selected = BTreeMap::new();
        for name in names {
            validate_language_name(name)?;
            let candidates = declarations
                .get(name.as_str())
                .map_or(&[][..], Vec::as_slice);
            let (provider, declaration) = match candidates {
                [candidate] => *candidate,
                [] => {
                    return Err(PqtyError::usage(format!(
                        "no AddHyphen declaration for required language {name}"
                    )));
                }
                _ => {
                    return Err(PqtyError::usage(format!(
                        "required language {name} is ambiguous"
                    )));
                }
            };
            let declaration = declaration.with_paths(|file| self.language_file(file))?;
            selected.insert(
                (declaration.name.clone(), provider.clone()),
                ResolvedLanguage {
                    provider: provider.clone(),
                    declaration,
                },
            );
        }
        Ok(LanguageManifest {
            schema: LANGUAGES_SCHEMA.to_string(),
            registry: self.registry(),
            languages: selected.into_values().collect(),
        })
    }

    fn language_file(&self, request: &str) -> Result<String, PqtyError> {
        let request = normalize_runfile(request).1;
        let providers = if request.contains('/') {
            self.providers_of_path(&request)
        } else {
            self.providers_of_file(&request)
        };
        let paths = providers
            .iter()
            .flat_map(|provider| {
                self.packages[*provider]
                    .runfiles
                    .iter()
                    .map(|path| normalize_runfile(path).1)
            })
            .filter(|path| matches_request(path, &request))
            .collect::<Vec<_>>();
        match paths.as_slice() {
            [path] => Ok(path.clone()),
            [] => Err(PqtyError::usage(format!(
                "declared language file is absent from the selected registry: {request}"
            ))),
            _ => Err(PqtyError::usage(format!(
                "declared language file has ambiguous ownership or paths: {request}"
            ))),
        }
    }
}

/// Add complete explicit language requirements to a lock.
///
/// Declaration providers and exact loader/pattern/exception paths are persisted
/// as consumer requirements. Hydrate the resulting lock to verify package bytes.
///
/// # Errors
/// Returns an error without changing the lock if names, files, or the registry
/// snapshot cannot be resolved consistently.
pub fn require_languages(
    lock: &mut LockFile,
    index: &TlpdbIndex,
    names: &[String],
) -> Result<LanguageManifest, PqtyError> {
    let manifest = index.resolve_languages(names)?;
    let providers = manifest.providers().collect::<Vec<_>>();
    let mut updated = lock.clone();
    require_runtime(&mut updated, index, &manifest.runtime_files(), &providers)?;
    *lock = updated;
    Ok(manifest)
}

fn validate_language_name(name: &str) -> Result<(), PqtyError> {
    if name.is_empty()
        || name.len() > 255
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(PqtyError::usage(format!("invalid language name: {name:?}")));
    }
    Ok(())
}

pub(super) fn parse_add_hyphen(action: &str) -> Result<Option<HyphenationDeclaration>, PqtyError> {
    let Some(rest) = action
        .trim_start()
        .strip_prefix("AddHyphen")
        .filter(|rest| {
            rest.is_empty() || rest.starts_with(char::is_whitespace) || rest.starts_with(r"\t")
        })
    else {
        return Ok(None);
    };
    let mut fields = BTreeMap::new();
    let mut token = String::new();
    let mut quote = None;
    let mut chars = rest.chars().chain(std::iter::once(' ')).peekable();
    while let Some(mut ch) = chars.next() {
        // TeX Live metadata also uses literal backslash-t separators. Preserve
        // those bytes inside quoted extension values.
        if quote.is_none() && ch == '\\' && chars.peek() == Some(&'t') {
            chars.next();
            ch = ' ';
        }
        if let Some(delimiter) = quote {
            if ch == delimiter {
                quote = None;
            } else {
                token.push(ch);
            }
        } else if ch == '"' || ch == '\'' {
            quote = Some(ch);
        } else if ch.is_whitespace() {
            if token.is_empty() {
                continue;
            }
            let (key, value) = token
                .split_once('=')
                .ok_or_else(|| PqtyError::usage("malformed AddHyphen key=value field"))?;
            if key.is_empty()
                || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                || value.chars().any(char::is_control)
                || fields.insert(key.to_string(), value.to_string()).is_some()
            {
                return Err(PqtyError::usage("invalid or repeated AddHyphen field"));
            }
            token.clear();
        } else {
            token.push(ch);
        }
    }
    if quote.is_some() {
        return Err(PqtyError::usage("unterminated AddHyphen quoted value"));
    }
    let name = fields
        .remove("name")
        .ok_or_else(|| PqtyError::usage("AddHyphen is missing name"))?;
    validate_language_name(&name)?;
    let synonyms = fields
        .remove("synonyms")
        .filter(|s| !s.is_empty())
        .map(|s| s.split(',').map(str::to_string).collect::<BTreeSet<_>>())
        .unwrap_or_default();
    for synonym in &synonyms {
        validate_language_name(synonym)?;
    }
    let loader = fields
        .remove("file")
        .ok_or_else(|| PqtyError::usage("AddHyphen is missing file"))?;
    validate_tds_path(&loader, "AddHyphen loader")?;
    let patterns = optional_files(&mut fields, "file_patterns")?;
    let exceptions = optional_files(&mut fields, "file_exceptions")?;
    let left_hyphen_min = minimum(&mut fields, "lefthyphenmin")?;
    let right_hyphen_min = minimum(&mut fields, "righthyphenmin")?;
    Ok(Some(HyphenationDeclaration {
        name,
        synonyms: synonyms.into_iter().collect(),
        loader,
        patterns,
        exceptions,
        left_hyphen_min,
        right_hyphen_min,
        attributes: fields
            .into_iter()
            .map(|(name, value)| LanguageAttribute { name, value })
            .collect(),
    }))
}

fn optional_files(
    fields: &mut BTreeMap<String, String>,
    key: &str,
) -> Result<Vec<String>, PqtyError> {
    let mut files = Vec::new();
    let Some(value) = fields.remove(key).filter(|value| !value.is_empty()) else {
        return Ok(files);
    };
    let mut unique = BTreeSet::new();
    for file in value.split(',') {
        validate_tds_path(file, "AddHyphen data file")?;
        if files.len() >= crate::MAX_PROVIDER_RUNFILES || !unique.insert(file) {
            return Err(PqtyError::usage(
                "oversized or repeated AddHyphen data file list",
            ));
        }
        files.push(file.to_string());
    }
    Ok(files)
}

fn minimum(fields: &mut BTreeMap<String, String>, key: &str) -> Result<u8, PqtyError> {
    fields
        .remove(key)
        .ok_or_else(|| PqtyError::usage(format!("AddHyphen is missing {key}")))?
        .parse()
        .map_err(|_| PqtyError::usage(format!("invalid AddHyphen {key}")))
}
