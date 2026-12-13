//! Every name the artifacts use, so that two files that refer to one thing agree.

use isograph_compiler::SelectableKey;

pub(crate) const RESOLVER: &str = "resolver";
pub(crate) const CONSTRUCTED_FIELD: &str = "constructedField";
pub(crate) const EXECUTION_PLAN: &str = "executionPlan";
pub(crate) const RUNTIME: &str = "@isograph/runtime";

pub(crate) const OUTPUT_TYPE: &str = "output_type";
pub(crate) const EXECUTION_PLAN_FILE: &str = "execution_plan";

/// `User__bestFriend__output_type`
pub(crate) fn output_type_name(key: SelectableKey) -> String {
    format!("{}__{}__output_type", key.entity, key.selectable)
}

/// `User__bestFriend__constructed_field`
pub(crate) fn constructed_field_name(key: SelectableKey) -> String {
    format!("{}__{}__constructed_field", key.entity, key.selectable)
}

/// `User__bestFriend__resolver`
pub(crate) fn resolver_alias(key: SelectableKey) -> String {
    format!("{}__{}__resolver", key.entity, key.selectable)
}

/// `User/bestFriend`
pub(crate) fn field_folder(key: SelectableKey) -> String {
    format!("{}/{}", key.entity, key.selectable)
}

/// The path of the artifact `<stem>.ts` of `key`, relative to the artifact folder.
pub(crate) fn artifact_path(key: SelectableKey, stem: &str) -> String {
    format!("{}/{stem}.ts", field_folder(key))
}
