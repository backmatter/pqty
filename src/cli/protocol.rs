use serde::{Deserialize, Serialize};

use crate::{
    CONVERGENCE_REPORT_SCHEMA, ENVIRONMENT_SCHEMA, LOCK_SCHEMA, PROGRESS_SCHEMA,
    TRACE_REPORT_SCHEMA, TRACE_SCHEMA,
};

#[allow(
    clippy::struct_excessive_bools,
    reason = "Protocol flags advertise independent features, not alternative states."
)]
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Capabilities {
    pub(crate) schema: String,
    pub(crate) version: String,
    pub(crate) lock_schema: String,
    pub(crate) environment_schema: String,
    pub(crate) trace_schema: String,
    pub(crate) trace_report_schema: String,
    pub(crate) convergence_report_schema: String,
    pub(crate) progress_schema: String,
    pub(crate) bundle_schema: String,
    pub(crate) languages_schema: String,
    pub(crate) file_manifest_schema: String,
    pub(crate) font_maps_schema: String,
    pub(crate) language_requirements: bool,
    pub(crate) file_export: bool,
    pub(crate) package_schema: String,
    pub(crate) package_mirror: bool,
    /// `install --reuse-matching-tree` is available.
    pub(crate) install_reuse_matching_tree: bool,
    /// `--registry` resolves against pqty registries, producing
    /// `pqty.lock/v2` and `pqty.env/v2`.
    pub(crate) registry_index: bool,
}

impl Capabilities {
    pub(crate) fn current() -> Self {
        Self {
            schema: "pqty.capabilities/v1".to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            lock_schema: LOCK_SCHEMA.to_string(),
            environment_schema: ENVIRONMENT_SCHEMA.to_string(),
            trace_schema: TRACE_SCHEMA.to_string(),
            trace_report_schema: TRACE_REPORT_SCHEMA.to_string(),
            convergence_report_schema: CONVERGENCE_REPORT_SCHEMA.to_string(),
            progress_schema: PROGRESS_SCHEMA.to_string(),
            bundle_schema: crate::BUNDLE_SCHEMA.to_string(),
            install_reuse_matching_tree: true,
            registry_index: true,
            languages_schema: crate::LANGUAGES_SCHEMA.to_string(),
            file_manifest_schema: crate::FILE_MANIFEST_SCHEMA.to_string(),
            font_maps_schema: crate::FONT_MAPS_SCHEMA.to_string(),
            language_requirements: true,
            file_export: true,
            package_schema: crate::PACKAGE_SCHEMA.to_string(),
            package_mirror: true,
        }
    }
}
