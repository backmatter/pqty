use std::path::Path;

use crate::{Registry, Release, Selection, normalize_runfile};

/// Package index that requests are resolved against.
///
/// [`TlpdbIndex`](crate::TlpdbIndex) implements it for TeX Live databases and
/// pqty registries.
pub trait PackageRegistry {
    /// Providers shipping `<stem>.<ext>` for the requested extensions.
    fn providers_of(&self, stem: &str, extensions: &[&str]) -> Vec<&str>;
    /// A unique provider shipping `<stem>.<ext>`, if the request is
    /// unambiguous.
    fn provider_of(&self, stem: &str, extensions: &[&str]) -> Option<&str> {
        let providers = self.providers_of(stem, extensions);
        (providers.len() == 1)
            .then(|| providers.first().copied())
            .flatten()
    }
    /// Providers shipping an exact requested basename such as `babel.def`.
    fn providers_of_file(&self, filename: &str) -> Vec<&str> {
        let path = Path::new(filename);
        let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
            return Vec::new();
        };
        let Some(extension) = path.extension().and_then(|extension| extension.to_str()) else {
            return Vec::new();
        };
        self.providers_of(stem, &[extension])
    }
    /// A unique provider shipping an exact basename.
    fn provider_of_file(&self, filename: &str) -> Option<&str> {
        let providers = self.providers_of_file(filename);
        (providers.len() == 1)
            .then(|| providers.first().copied())
            .flatten()
    }
    /// Concrete OTF/TTF basenames and providers matching a font-loader stem.
    ///
    /// Consumers use this only for an explicitly typed `font-family` trace
    /// input, never as a case-insensitive fallback for ordinary TeX files.
    fn font_file_candidates<'a>(&'a self, _stem: &str) -> Vec<(&'a str, &'a str)> {
        Vec::new()
    }
    /// Providers shipping an exact normalized TDS path.
    fn providers_of_path(&self, _path: &str) -> Vec<&str> {
        Vec::new()
    }
    /// A unique provider shipping an exact normalized TDS path.
    fn provider_of_path(&self, path: &str) -> Option<&str> {
        let providers = self.providers_of_path(path);
        (providers.len() == 1)
            .then(|| providers.first().copied())
            .flatten()
    }
    /// Metadata (version + dependency edges) for a provider.
    fn package(&self, provider: &str) -> Option<&IndexPackage>;
    /// Registry record describing this index, for the lock.
    fn registry(&self) -> Registry;
    /// Every registry this index combines, starting with [`Self::registry`].
    fn registries(&self) -> Vec<Registry> {
        vec![self.registry()]
    }
    /// Providers of a font family or face, each with a font file that has its
    /// name. Fonts called by a name that no filename resembles are not found.
    fn providers_of_font(&self, _name: &str) -> Vec<(String, String)> {
        Vec::new()
    }

    /// The registry that supplies a provider.
    fn registry_of(&self, _provider: &str) -> Registry {
        self.registry()
    }
    /// Published release behind a provider, when a pqty registry supplies it.
    fn release(&self, _provider: &str) -> Option<&Release> {
        None
    }
    /// Releases the project selected explicitly from a pqty registry.
    fn selections(&self) -> &[Selection] {
        &[]
    }
}

/// Parsed metadata for one provider in a package registry.
#[derive(Debug, Clone)]
pub struct IndexPackage {
    /// Registry version or revision string used for audit output.
    pub version: String,
    /// TeX Live category (`Package`, `TLCore`, `Collection`, ...).
    pub category: String,
    /// Provider names declared as dependencies by the registry.
    pub depends: Vec<String>,
    /// `execute addMap` / `execute addMixedMap` registry actions.
    pub font_maps: Vec<String>,
    /// Typed Map/MixedMap/KanjiMap declarations, including unresolved templates.
    pub font_map_declarations: Vec<super::font_map::FontMapDeclaration>,
    /// Engine-neutral `execute AddHyphen` language declarations.
    pub hyphenation: Vec<super::language::HyphenationDeclaration>,
    /// Runtime files (relative to TEXMF root), used by `materialize`.
    pub runfiles: Vec<String>,
    /// sha512 of the `.tar.xz` container. Present only in the tlnet tlpdb, not
    /// the installed one (which strips container metadata).
    pub container_checksum: Option<String>,
    /// Size of the container in bytes (tlnet tlpdb only).
    pub container_size: Option<u64>,
}

impl IndexPackage {
    /// Whether the provider ships anything that a document can load.
    pub(crate) fn belongs_to_package_layer(&self) -> bool {
        matches!(self.category.as_str(), "Package" | "TLCore" | "ConTeXt")
            && self.runfiles.iter().any(|path| {
                if !is_texmf_runfile(path) {
                    return false;
                }
                let (_, path) = normalize_runfile(path);
                !matches!(path.split('/').next(), Some("doc" | "source"))
            })
    }
}

pub(crate) fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// Whether a normalized TDS path answers a request, which is either a whole
/// path or only a file name.
pub(super) fn matches_request(path: &str, request: &str) -> bool {
    if request.contains('/') {
        path == request
    } else {
        basename(path) == request
    }
}

/// Distribution-root helpers and platform binaries are not TEXMF inputs.
/// Explicit distribution prefixes identify arbitrary TEXMF subdirectories;
/// bare paths retain the conventional TDS roots supported by custom indexes.
pub(crate) fn is_texmf_runfile(path: &str) -> bool {
    if let Some(path) = path
        .strip_prefix("RELOC/")
        .or_else(|| path.strip_prefix("texmf-dist/"))
    {
        return !matches!(path.split('/').next(), Some("tlpkg" | "bin"));
    }
    matches!(
        path.split('/').next(),
        Some(
            "tex"
                | "bibtex"
                | "fonts"
                | "makeindex"
                | "dvips"
                | "dvipdfmx"
                | "metafont"
                | "metapost"
                | "omega"
                | "scripts"
                | "web2c"
                | "tex4ht"
                | "xindy"
                | "asymptote"
        )
    )
}
