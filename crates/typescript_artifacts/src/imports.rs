//! What a module refers to in other files, and the import statements for it.

use std::collections::{BTreeMap, BTreeSet};

use common_lang_types::{Diagnostic, DiagnosticResult, RelativePathToSourceFile};
use intern::Lookup;
use isograph_compiler::{
    ArtifactPath, ClientId, CompilationProfile, HostLanguage, IsographDb, SelectableKey,
};
use prelude::{ErrClone, Postfix};

use crate::TypeScriptLiteralContext;
use crate::module::{Import, ImportKind, ImportSpecifier};
use crate::names::{RESOLVER, RUNTIME, resolver_alias};
use crate::project::{field_export, source_from_artifact_folder};

/// What the items of one module refer to in other files, accumulated while the items are built.
#[derive(Default)]
pub(crate) struct ModuleImports(BTreeSet<ImportedName>);

/// One thing a module refers to that another file exports.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum ImportedName {
    /// `import type { <name> } from '@isograph/runtime'`
    RuntimeType(RuntimeTypeName),
    /// The function of a field, from the source file that exports it.
    Resolver(SelectableKey),
    /// The function of a field as a type, under the local name `resolver`, from the source file
    /// that exports it.
    ResolverType(SelectableKey),
}

/// A type that `@isograph/runtime` exports.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum RuntimeTypeName {
    CheckedConstructedField,
    ConstructedOnRecord,
    ExecutionPlan,
    SelectionName,
}

impl RuntimeTypeName {
    /// The name as `@isograph/runtime` exports it.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            RuntimeTypeName::CheckedConstructedField => "CheckedConstructedField",
            RuntimeTypeName::ConstructedOnRecord => "ConstructedOnRecord",
            RuntimeTypeName::ExecutionPlan => "ExecutionPlan",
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
    specifier: ImportSpecifier,
}

/// The import statements of the module at `importer` for `imports`: one statement for each
/// module and kind, packages first and then relative modules, each in byte order of the
/// specifier, with the names of a statement in byte order of their local names. `Err` when an
/// imported field has no exported const, or when a source file has no path from the artifact
/// folder.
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
            BTreeMap::<(ImportedModule, ImportKind), BTreeMap<String, ImportSpecifier>>::new(),
            |mut statements, binding| {
                let binding = binding?;
                statements
                    .entry((binding.from, binding.kind))
                    .or_default()
                    .insert(binding.specifier.local_name().to_owned(), binding.specifier);
                statements.wrap_ok::<Diagnostic>()
            },
        )?
        .into_iter()
        .map(|((from, kind), specifiers)| Import {
            kind,
            specifiers: specifiers.into_values().collect(),
            from: match from {
                ImportedModule::Package(package) => package.to_owned(),
                ImportedModule::Relative(specifier) => specifier,
            },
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
    match name {
        ImportedName::RuntimeType(name) => ImportedBinding {
            from: ImportedModule::Package(RUNTIME),
            kind: ImportKind::Type,
            specifier: ImportSpecifier::plain(name.as_str()),
        }
        .wrap_ok(),
        ImportedName::Resolver(key) => {
            let export = field_export(db, client, key.entity, key.selectable).clone_err()?;
            ImportedBinding {
                from: source_module(db, importer, export.path)?,
                kind: ImportKind::Value,
                specifier: ImportSpecifier::renamed(export.name.lookup(), resolver_alias(key)),
            }
            .wrap_ok()
        }
        ImportedName::ResolverType(key) => {
            let export = field_export(db, client, key.entity, key.selectable).clone_err()?;
            ImportedBinding {
                from: source_module(db, importer, export.path)?,
                kind: ImportKind::Type,
                specifier: ImportSpecifier::renamed(export.name.lookup(), RESOLVER.to_owned()),
            }
            .wrap_ok()
        }
    }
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
/// at `importer` names it: one `..` for each folder between the artifact folder and `importer`,
/// then `target`.
fn relative_module(importer: &ArtifactPath, target: &str) -> ImportedModule {
    let from_importer = importer
        .0
        .split('/')
        .skip(1)
        .map(|_| "..")
        .chain(std::iter::once(target))
        .collect::<Vec<_>>()
        .join("/");
    ImportedModule::Relative(if from_importer.starts_with("../") {
        from_importer
    } else {
        format!("./{from_importer}")
    })
}
