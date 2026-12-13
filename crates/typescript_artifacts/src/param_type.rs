use common_lang_types::{DiagnosticResult, EntityName, SelectableName};
use intern::Lookup;
use isograph_compiler::{
    ArtifactPath, ClientId, CompilationProfile, HostLanguage, IsographDb, ReaderSelection,
    ReaderSelectionSet, SelectableKey, SelectableKind, selectable_kind,
    selectable_reader_selection_set, selection_set_target,
};
use pico_macros::memo;
use prelude::{ErrClone, Postfix};

use crate::imports::{ImportedName, ModuleImports, import_statements};
use crate::module::{
    ReadonlyProperty, TypeAlias, TypeScriptItem, TypeScriptKeyword, TypeScriptModule,
    TypeScriptType,
};
use crate::names::{
    PARAM_TYPE, artifact_path, constructed_field_name, entity_alias, output_type_name,
    param_type_name,
};
use crate::{TypeScriptLiteralContext, printed};

/// `<E>/<f>/param_type.ts` of `field entity.selectable`.
#[memo]
pub(crate) fn param_type_artifact<TProfile: CompilationProfile>(
    db: &IsographDb<TProfile>,
    client: ClientId,
    entity: EntityName,
    selectable: SelectableName,
) -> DiagnosticResult<(ArtifactPath, String)>
where
    TProfile::HostLanguage: HostLanguage<LiteralContext = TypeScriptLiteralContext>,
{
    printed(param_type_module(
        db,
        client,
        SelectableKey { entity, selectable },
    )?)
}

/// `<E>/<f>/param_type.ts`: what the field's function receives.
pub(crate) fn param_type_module<TProfile: CompilationProfile>(
    db: &IsographDb<TProfile>,
    client: ClientId,
    field: SelectableKey,
) -> DiagnosticResult<TypeScriptModule>
where
    TProfile::HostLanguage: HostLanguage<LiteralContext = TypeScriptLiteralContext>,
{
    let data = selectable_reader_selection_set(db, client, field.entity, field.selectable)
        .clone_err()?
        .as_ref();
    let mut imports = ModuleImports::default();
    let data_type = match data {
        None => TypeScriptType::Keyword(TypeScriptKeyword::Null),
        Some(data) => object_type(db, client, field.entity, data, &mut imports)?,
    };
    imports.add(ImportedName::EntityType(field.entity));
    let self_type =
        TypeScriptType::typeof_query(entity_alias(field.entity).as_str(), &[], Vec::new());
    let items = TypeScriptItem::ExportedTypeAlias(TypeAlias {
        name: param_type_name(field),
        type_params: Vec::new(),
        aliased: TypeScriptType::Object(vec![
            property("data", data_type),
            property("parameters", empty_object()),
            property("self", self_type),
        ]),
    })
    .wrap_vec();
    let path = ArtifactPath(artifact_path(field, PARAM_TYPE));
    TypeScriptModule {
        imports: import_statements(db, client, path.reference(), imports)?,
        path,
        items,
    }
    .wrap_ok()
}

/// One `readonly <alias>: <type>` per selection of `selection_set`, a selection set on
/// `parent`, in written order, or `Record<PropertyKey, never>` for an empty selection set.
fn object_type<TProfile: CompilationProfile>(
    db: &IsographDb<TProfile>,
    client: ClientId,
    parent: EntityName,
    selection_set: &ReaderSelectionSet,
    imports: &mut ModuleImports,
) -> DiagnosticResult<TypeScriptType> {
    if selection_set.0.is_empty() {
        return empty_object().wrap_ok();
    }
    TypeScriptType::Object(
        selection_set
            .0
            .iter()
            .map(|selection| {
                property(
                    selection.alias.lookup(),
                    selected_type(db, client, parent, selection, imports)?,
                )
                .wrap_ok()
            })
            .collect::<DiagnosticResult<Vec<_>>>()?,
    )
    .wrap_ok()
}

/// The type a reader gets for a selection without braces of `field`, a selectable of this
/// `kind`.
pub(crate) fn type_without_selection_set(
    field: SelectableKey,
    kind: SelectableKind,
    imports: &mut ModuleImports,
) -> TypeScriptType {
    match kind {
        SelectableKind::Opaque => {
            imports.add(ImportedName::OutputType(field));
            TypeScriptType::reference(output_type_name(field).as_str())
        }
        SelectableKind::To(_) => return_type(constructed_field_function(
            field,
            "noSelectionSet",
            Vec::new(),
            imports,
        )),
    }
}

/// `typeof <E>__<f>__constructed_field.<function><args>`
fn constructed_field_function(
    field: SelectableKey,
    function: &str,
    args: Vec<TypeScriptType>,
    imports: &mut ModuleImports,
) -> TypeScriptType {
    imports.add(ImportedName::ConstructedField(field));
    TypeScriptType::typeof_query(constructed_field_name(field).as_str(), &[function], args)
}

/// The type a reader gets for `selection`, in a selection set on `parent`.
fn selected_type<TProfile: CompilationProfile>(
    db: &IsographDb<TProfile>,
    client: ClientId,
    parent: EntityName,
    selection: &ReaderSelection,
    imports: &mut ModuleImports,
) -> DiagnosticResult<TypeScriptType> {
    let field = SelectableKey {
        entity: parent,
        selectable: selection.name,
    };
    match selection.selection_set.as_ref() {
        None => type_without_selection_set(
            field,
            selectable_kind(db, client, parent, selection.name)
                .clone_err()?
                .dereference(),
            imports,
        )
        .wrap_ok(),
        Some(nested) => {
            let nested_type = object_type(
                db,
                client,
                selection_set_target(db, client, parent, selection.name)
                    .clone_err()?
                    .dereference(),
                nested,
                imports,
            )?;
            return_type(constructed_field_function(
                field,
                "readerSelectionSet",
                vec![
                    TypeScriptType::Keyword(TypeScriptKeyword::Unknown),
                    nested_type,
                ],
                imports,
            ))
            .wrap_ok()
        }
    }
}

fn return_type(function: TypeScriptType) -> TypeScriptType {
    TypeScriptType::generic("ReturnType", function.wrap_vec())
}

/// `Record<PropertyKey, never>`
fn empty_object() -> TypeScriptType {
    TypeScriptType::generic(
        "Record",
        vec![
            TypeScriptType::reference("PropertyKey"),
            TypeScriptType::Keyword(TypeScriptKeyword::Never),
        ],
    )
}

fn property(name: &str, type_: TypeScriptType) -> ReadonlyProperty {
    ReadonlyProperty {
        name: name.to_owned(),
        type_,
    }
}
