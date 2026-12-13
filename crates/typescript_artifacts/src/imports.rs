//! What a module refers to in other files, and the import statements for it.

use std::collections::{BTreeMap, BTreeSet};

use common_lang_types::{Diagnostic, DiagnosticResult, EntityName, RelativePathToSourceFile};
use intern::Lookup;
use isograph_compiler::{
    ArtifactPath, ClientId, CompilationProfile, HostLanguage, IsographDb, SelectableKey,
};
use prelude::{ErrClone, Postfix};

use crate::TypeScriptLiteralContext;
use crate::module::{Import, ImportClause, ImportKind, ImportSpecifier};
use crate::names::{
    DISPOSABLE_TYPES, ENTRYPOINT, EXECUTE_ENTRYPOINT, EXECUTION_PLAN, EXECUTION_PLAN_FILE,
    ITEM_CLEANUP_PAIR, OUTPUT_TYPE, PARAM_TYPE, RESOLVER, RUNTIME, artifact_module,
    constructed_field_name, entity_alias, entrypoint_import_name, output_type_name,
    param_type_name, resolver_alias,
};
use crate::project::{entity_export, field_export, source_from_artifact_folder};

/// What the items of one module refer to in other files, accumulated while the items are built.
#[derive(Default)]
pub(crate) struct ModuleImports(BTreeSet<ImportedName>);

/// One thing a module refers to that another file exports.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum ImportedName {
    /// `import type { <name> } from '@isograph/runtime'`
    RuntimeType(RuntimeTypeName),
    /// `import { executeEntrypoint } from '@isograph/runtime'`
    ExecuteEntrypoint,
    /// `import type { ItemCleanupPair } from '@isograph/disposable-types'`
    ItemCleanupPair,
    /// The function of a field, from the source file that exports it.
    Resolver(SelectableKey),
    /// The function of a field as a type, under the local name `resolver`, from the source file
    /// that exports it.
    ResolverType(SelectableKey),
    /// The backing type of an entity, from the source file that exports it.
    EntityType(EntityName),
    /// The output type of a field declared without `to`, from the field's `output_type.ts`.
    OutputType(SelectableKey),
    /// The three functions of a field declared with `to`, from the field's `output_type.ts`.
    ConstructedField(SelectableKey),
    /// The param type of a field, from the field's `param_type.ts`.
    ParamType(SelectableKey),
    /// The default export of an entrypoint's `execution_plan.ts`.
    ExecutionPlan(SelectableKey),
    /// The default export of an entrypoint's `entrypoint.ts`, as a type.
    Entrypoint(SelectableKey),
}

/// A type that `@isograph/runtime` exports.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum RuntimeTypeName {
    CheckedConstructedField,
    ConstructedOnRecord,
    DisposableIdentityWithInput,
    DisposableIdentityWithInputTo,
    Entity,
    ExecutionPlan,
    IdentityWithInput,
    IdentityWithInputTo,
    MatchesWhitespaceAndString,
    SelectionName,
}

impl RuntimeTypeName {
    /// The name as `@isograph/runtime` exports it.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            RuntimeTypeName::CheckedConstructedField => "CheckedConstructedField",
            RuntimeTypeName::ConstructedOnRecord => "ConstructedOnRecord",
            RuntimeTypeName::DisposableIdentityWithInput => "DisposableIdentityWithInput",
            RuntimeTypeName::DisposableIdentityWithInputTo => "DisposableIdentityWithInputTo",
            RuntimeTypeName::Entity => "Entity",
            RuntimeTypeName::ExecutionPlan => "ExecutionPlan",
            RuntimeTypeName::IdentityWithInput => "IdentityWithInput",
            RuntimeTypeName::IdentityWithInputTo => "IdentityWithInputTo",
            RuntimeTypeName::MatchesWhitespaceAndString => "MatchesWhitespaceAndString",
            RuntimeTypeName::SelectionName => "SelectionName",
        }
    }
}

impl ModuleImports {
    pub(crate) fn add(&mut self, name: ImportedName) {
        self.0.insert(name);
    }
}

/// The module that an import statement names. The derived order is the order of a module's
/// import statements: a package is before a relative module, and each is in byte order of its
/// specifier.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum ImportedModule {
    Package(&'static str),
    /// A specifier that starts with `./` or `../`.
    Relative(String),
}

/// One imported name as an import statement writes it.
struct ImportedBinding {
    from: ImportedModule,
    kind: ImportKind,
    binding: Binding,
}

enum Binding {
    /// `import <local> from`
    Default(String),
    /// `import { <specifier> } from`
    Named(ImportSpecifier),
}

/// What the import statements of one module and kind bind.
#[derive(Default)]
struct Bindings {
    defaults: BTreeSet<String>,
    /// The specifiers of the named clause, by local name.
    named: BTreeMap<String, ImportSpecifier>,
}

/// The import statements of the module at `importer` for `imports`. The statements of packages
/// are first, then the statements of relative modules, each in byte order of the specifier.
/// The statements of one module are in the order `import type` then `import`, and a default
/// import is before the named imports, whose names are in byte order of their local names.
/// `Err` when an imported entity or field has no exported const, or when a source file has no
/// path from the artifact folder.
pub(crate) fn import_statements<TProfile: CompilationProfile>(
    db: &IsographDb<TProfile>,
    client: ClientId,
    importer: &ArtifactPath,
    imports: ModuleImports,
) -> DiagnosticResult<Vec<Import>>
where
    TProfile::HostLanguage: HostLanguage<LiteralContext = TypeScriptLiteralContext>,
{
    imports
        .0
        .into_iter()
        .map(|name| imported_binding(db, client, importer, name))
        .try_fold(
            BTreeMap::<(ImportedModule, ImportKind), Bindings>::new(),
            |mut statements, imported| {
                let imported = imported?;
                let bindings = statements
                    .entry((imported.from, imported.kind))
                    .or_default();
                match imported.binding {
                    Binding::Default(local) => {
                        bindings.defaults.insert(local);
                    }
                    Binding::Named(specifier) => {
                        bindings
                            .named
                            .insert(specifier.local_name().to_owned(), specifier);
                    }
                }
                statements.wrap_ok::<Diagnostic>()
            },
        )?
        .into_iter()
        .flat_map(|((from, kind), bindings)| {
            let from = match from {
                ImportedModule::Package(package) => package.to_owned(),
                ImportedModule::Relative(specifier) => specifier,
            };
            let named = (!bindings.named.is_empty())
                .then(|| ImportClause::Named(bindings.named.into_values().collect()));
            bindings
                .defaults
                .into_iter()
                .map(ImportClause::Default)
                .chain(named)
                .map(move |clause| Import {
                    kind,
                    clause,
                    from: from.clone(),
                })
        })
        .collect::<Vec<_>>()
        .wrap_ok()
}

/// How the module at `importer` imports `name`.
fn imported_binding<TProfile: CompilationProfile>(
    db: &IsographDb<TProfile>,
    client: ClientId,
    importer: &ArtifactPath,
    name: ImportedName,
) -> DiagnosticResult<ImportedBinding>
where
    TProfile::HostLanguage: HostLanguage<LiteralContext = TypeScriptLiteralContext>,
{
    let artifact = |key: SelectableKey, stem: &str| {
        relative_module(importer, artifact_module(key, stem).as_str())
    };
    let named_type = |from: ImportedModule, specifier: ImportSpecifier| ImportedBinding {
        from,
        kind: ImportKind::Type,
        binding: Binding::Named(specifier),
    };
    match name {
        ImportedName::RuntimeType(name) => named_type(
            ImportedModule::Package(RUNTIME),
            ImportSpecifier::plain(name.as_str()),
        ),
        ImportedName::ExecuteEntrypoint => ImportedBinding {
            from: ImportedModule::Package(RUNTIME),
            kind: ImportKind::Value,
            binding: Binding::Named(ImportSpecifier::plain(EXECUTE_ENTRYPOINT)),
        },
        ImportedName::ItemCleanupPair => named_type(
            ImportedModule::Package(DISPOSABLE_TYPES),
            ImportSpecifier::plain(ITEM_CLEANUP_PAIR),
        ),
        ImportedName::Resolver(key) => {
            let export = field_export(db, client, key.entity, key.selectable).clone_err()?;
            ImportedBinding {
                from: source_module(db, importer, export.path)?,
                kind: ImportKind::Value,
                binding: Binding::Named(ImportSpecifier::renamed(
                    export.name.lookup(),
                    resolver_alias(key),
                )),
            }
        }
        ImportedName::ResolverType(key) => {
            let export = field_export(db, client, key.entity, key.selectable).clone_err()?;
            named_type(
                source_module(db, importer, export.path)?,
                ImportSpecifier::renamed(export.name.lookup(), RESOLVER.to_owned()),
            )
        }
        ImportedName::EntityType(entity) => {
            let export = entity_export(db, client, entity).clone_err()?;
            named_type(
                source_module(db, importer, export.path)?,
                ImportSpecifier::renamed(export.name.lookup(), entity_alias(entity)),
            )
        }
        ImportedName::OutputType(key) => named_type(
            artifact(key, OUTPUT_TYPE),
            ImportSpecifier::plain(output_type_name(key).as_str()),
        ),
        ImportedName::ConstructedField(key) => named_type(
            artifact(key, OUTPUT_TYPE),
            ImportSpecifier::plain(constructed_field_name(key).as_str()),
        ),
        ImportedName::ParamType(key) => named_type(
            artifact(key, PARAM_TYPE),
            ImportSpecifier::plain(param_type_name(key).as_str()),
        ),
        ImportedName::ExecutionPlan(key) => ImportedBinding {
            from: artifact(key, EXECUTION_PLAN_FILE),
            kind: ImportKind::Value,
            binding: Binding::Default(EXECUTION_PLAN.to_owned()),
        },
        ImportedName::Entrypoint(key) => ImportedBinding {
            from: artifact(key, ENTRYPOINT),
            kind: ImportKind::Type,
            binding: Binding::Default(entrypoint_import_name(key)),
        },
    }
    .wrap_ok()
}

/// The source file at `path`, as the module at `importer` names it.
fn source_module<TProfile: CompilationProfile>(
    db: &IsographDb<TProfile>,
    importer: &ArtifactPath,
    path: RelativePathToSourceFile,
) -> DiagnosticResult<ImportedModule> {
    relative_module(
        importer,
        source_from_artifact_folder(db, path).clone_err()?.as_str(),
    )
    .wrap_ok()
}

/// The module at `target`, a path from the artifact folder without an extension, as the module
/// at `importer` names it. A module in the folder of `importer` is `./<file>`. Any other module
/// is one `..` for each folder between the artifact folder and `importer`, then `target`.
fn relative_module(importer: &ArtifactPath, target: &str) -> ImportedModule {
    let importer_folder = importer.0.rsplit_once('/').map(|(folder, _)| folder);
    let from_importer = match target.rsplit_once('/') {
        Some((folder, file)) if importer_folder == folder.wrap_some() => file.to_owned(),
        Some(_) | None => importer_folder
            .into_iter()
            .flat_map(|folder| folder.split('/'))
            .map(|_| "..")
            .chain(std::iter::once(target))
            .collect::<Vec<_>>()
            .join("/"),
    };
    ImportedModule::Relative(if from_importer.starts_with("../") {
        from_importer
    } else {
        format!("./{from_importer}")
    })
}
