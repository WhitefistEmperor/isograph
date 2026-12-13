use common_lang_types::{DiagnosticResult, EntityName, SelectableName};
use isograph_compiler::{
    ArtifactPath, ClientId, CompilationProfile, DeclaredFieldTarget, HostLanguage, IsographDb,
    SelectableDeclarationDirectiveSet, SelectableKey, declared_field,
};
use pico_macros::memo;
use prelude::{ErrClone, Postfix};

use crate::imports::{ImportedName, ModuleImports, RuntimeTypeName, import_statements};
use crate::module::{
    DeclaredConst, IndexedAccess, TypeAlias, TypeScriptItem, TypeScriptKeyword, TypeScriptModule,
    TypeScriptType,
};
use crate::names::{
    CONSTRUCTED_FIELD, OUTPUT_TYPE, RESOLVER, artifact_path, constructed_field_name,
    output_type_name,
};
use crate::{TypeScriptLiteralContext, printed};

/// `<E>/<f>/output_type.ts` of `field entity.selectable`.
#[memo]
pub(crate) fn output_type_artifact<TProfile: CompilationProfile>(
    db: &IsographDb<TProfile>,
    client: ClientId,
    entity: EntityName,
    selectable: SelectableName,
) -> DiagnosticResult<(ArtifactPath, String)>
where
    TProfile::HostLanguage: HostLanguage<LiteralContext = TypeScriptLiteralContext>,
{
    printed(output_type_module(
        db,
        client,
        SelectableKey { entity, selectable },
    )?)
}

/// `<E>/<f>/output_type.ts`: the type of what the field's function returns. For a field declared
/// with `to`, the field's three functions as `<E>__<f>__constructed_field`.
pub(crate) fn output_type_module<TProfile: CompilationProfile>(
    db: &IsographDb<TProfile>,
    client: ClientId,
    field: SelectableKey,
) -> DiagnosticResult<TypeScriptModule>
where
    TProfile::HostLanguage: HostLanguage<LiteralContext = TypeScriptLiteralContext>,
{
    let declared = declared_field(db, client, field.entity, field.selectable).clone_err()?;
    let mut imports = ModuleImports::default();
    let returned = resolver_return_type(field, declared.directive_set, &mut imports);
    let items = match declared.target {
        DeclaredFieldTarget::Opaque => TypeScriptItem::ExportedTypeAlias(TypeAlias {
            name: output_type_name(field),
            type_params: Vec::new(),
            aliased: returned,
        })
        .wrap_vec(),
        DeclaredFieldTarget::To(_) => vec![
            TypeScriptItem::DeclaredConst(DeclaredConst {
                name: CONSTRUCTED_FIELD.to_owned(),
                type_: returned,
            }),
            TypeScriptItem::ExportedDeclaredConst(DeclaredConst {
                name: constructed_field_name(field),
                type_: checked_constructed_field(&mut imports),
            }),
        ],
    };
    let path = ArtifactPath(artifact_path(field, OUTPUT_TYPE));
    TypeScriptModule {
        imports: import_statements(db, client, path.reference(), imports)?,
        path,
        items,
    }
    .wrap_ok()
}

/// `ReturnType<typeof resolver>` of `field`, and `[0]` of it for a field declared `@disposable`.
fn resolver_return_type(
    field: SelectableKey,
    directive_set: SelectableDeclarationDirectiveSet,
    imports: &mut ModuleImports,
) -> TypeScriptType {
    imports.add(ImportedName::ResolverType(field));
    let returned = TypeScriptType::generic(
        "ReturnType",
        TypeScriptType::typeof_query(RESOLVER, &[], Vec::new()).wrap_vec(),
    );
    match directive_set {
        SelectableDeclarationDirectiveSet::None(_) => returned,
        SelectableDeclarationDirectiveSet::Disposable(_) => TypeScriptType::IndexedAccess(
            IndexedAccess {
                object: returned,
                index: 0,
            }
            .boxed(),
        ),
    }
}

/// `CheckedConstructedField<typeof constructedField, typeof
/// constructedField.mergedSelectionSet<ConstructedOnRecord>, typeof
/// constructedField.readerSelectionSet<ConstructedOnRecord, object>>`
fn checked_constructed_field(imports: &mut ModuleImports) -> TypeScriptType {
    imports.add(ImportedName::RuntimeType(
        RuntimeTypeName::ConstructedOnRecord,
    ));
    let on_record = || TypeScriptType::reference(RuntimeTypeName::ConstructedOnRecord.as_str());
    imports.add(ImportedName::RuntimeType(
        RuntimeTypeName::CheckedConstructedField,
    ));
    TypeScriptType::generic(
        RuntimeTypeName::CheckedConstructedField.as_str(),
        vec![
            TypeScriptType::typeof_query(CONSTRUCTED_FIELD, &[], Vec::new()),
            TypeScriptType::typeof_query(
                CONSTRUCTED_FIELD,
                &["mergedSelectionSet"],
                on_record().wrap_vec(),
            ),
            TypeScriptType::typeof_query(
                CONSTRUCTED_FIELD,
                &["readerSelectionSet"],
                vec![
                    on_record(),
                    TypeScriptType::Keyword(TypeScriptKeyword::Object),
                ],
            ),
        ],
    )
}
