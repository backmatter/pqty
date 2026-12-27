use serde::Serialize;

use crate::{
    CONVERGENCE_REPORT_SCHEMA, ENVIRONMENT_SCHEMA, LOCK_SCHEMA, PROGRESS_SCHEMA,
    TRACE_REPORT_SCHEMA, TRACE_SCHEMA,
};

#[allow(
    clippy::struct_excessive_bools,
    reason = "Protocol flags advertise independent features, not alternative states."
)]
#[derive(Debug, Serialize)]
pub(crate) struct Capabilities {
    pub(crate) schema: &'static str,
    pub(crate) version: &'static str,
    pub(crate) lock_schema: &'static str,
    pub(crate) environment_schema: &'static str,
    pub(crate) trace_schema: &'static str,
    pub(crate) trace_report_schema: &'static str,
    pub(crate) convergence_report_schema: &'static str,
    pub(crate) progress_schema: &'static str,
    pub(crate) bundle_schema: &'static str,
    pub(crate) languages_schema: &'static str,
    pub(crate) file_manifest_schema: &'static str,
    pub(crate) font_maps_schema: &'static str,
    pub(crate) language_requirements: bool,
    pub(crate) file_export: bool,
    pub(crate) package_schema: &'static str,
    pub(crate) package_mirror: bool,
    /// `install --reuse-matching-tree` is available.
    pub(crate) install_reuse_matching_tree: bool,
    /// `lock --provided` and optional trace inputs are available.
    pub(crate) engine_files: bool,
    /// `--registry` resolves against pqty registries, producing
    /// `pqty.lock/v2` and `pqty.env/v2`.
    pub(crate) registry_index: bool,
}

impl Capabilities {
    pub(crate) fn current() -> Self {
        Self {
            schema: "pqty.capabilities/v1",
            version: env!("CARGO_PKG_VERSION"),
            lock_schema: LOCK_SCHEMA,
            environment_schema: ENVIRONMENT_SCHEMA,
            trace_schema: TRACE_SCHEMA,
            trace_report_schema: TRACE_REPORT_SCHEMA,
            convergence_report_schema: CONVERGENCE_REPORT_SCHEMA,
            progress_schema: PROGRESS_SCHEMA,
            bundle_schema: crate::BUNDLE_SCHEMA,
            install_reuse_matching_tree: true,
            engine_files: true,
            registry_index: true,
            languages_schema: crate::LANGUAGES_SCHEMA,
            file_manifest_schema: crate::FILE_MANIFEST_SCHEMA,
            font_maps_schema: crate::FONT_MAPS_SCHEMA,
            language_requirements: true,
            file_export: true,
            package_schema: crate::PACKAGE_SCHEMA,
            package_mirror: true,
        }
    }
}
