use common_lang_types::{DiagnosticResult, EntityName, SelectableName};
use isograph_compiler::{
    ArtifactPath, ClientId, CompilationProfile, HostLanguage, IsographDb, SelectableKey,
    selectable_kind,
};
use pico_macros::memo;
use prelude::{ErrClone, Postfix};

use crate::imports::{ImportedName, ModuleImports, import_statements};
use crate::module::{
    ArrowFunction, AsExpression, CallExpression, Expression, TypeScriptItem, TypeScriptModule,
    TypeScriptType, TypedName,
};
use crate::names::{
    ENTRYPOINT, EXECUTE_ENTRYPOINT, EXECUTION_PLAN, ITEM_CLEANUP_PAIR, artifact_path, entity_alias,
};
use crate::param_type::type_without_selection_set;
use crate::{TypeScriptLiteralContext, printed};

const RECORD: &str = "record";

/// `<E>/<f>/entrypoint.ts` of `entrypoint entity.selectable`.
#[memo]
pub(crate) fn entrypoint_artifact<TProfile: CompilationProfile>(
    db: &IsographDb<TProfile>,
    client: ClientId,
    entity: EntityName,
    selectable: SelectableName,
) -> DiagnosticResult<(ArtifactPath, String)>
where
    TProfile::HostLanguage: HostLanguage<LiteralContext = TypeScriptLiteralContext>,
{
    printed(entrypoint_module(
        db,
        client,
        SelectableKey { entity, selectable },
    )?)
}

/// `<E>/<f>/entrypoint.ts`: runs the entrypoint's plan on the root record the caller passes.
/// It returns what a selection of the entrypoint's field without braces reads.
pub(crate) fn entrypoint_module<TProfile: CompilationProfile>(
    db: &IsographDb<TProfile>,
    client: ClientId,
    entrypoint: SelectableKey,
) -> DiagnosticResult<TypeScriptModule>
where
    TProfile::HostLanguage: HostLanguage<LiteralContext = TypeScriptLiteralContext>,
{
    let kind = selectable_kind(db, client, entrypoint.entity, entrypoint.selectable)
        .clone_err()?
        .dereference();
    let mut imports = ModuleImports::default();
    imports.add(ImportedName::EntityType(entrypoint.entity));
    let record_type =
        TypeScriptType::typeof_query(entity_alias(entrypoint.entity).as_str(), &[], Vec::new());
    imports.add(ImportedName::ExecutionPlan(entrypoint));
    let plan = Expression::Call(
        CallExpression {
            callee: Expression::Identifier(EXECUTION_PLAN.to_owned()),
            args: Vec::new(),
        }
        .boxed(),
    );
    imports.add(ImportedName::ExecuteEntrypoint);
    let executed = Expression::Call(
        CallExpression {
            callee: Expression::Identifier(EXECUTE_ENTRYPOINT.to_owned()),
            args: vec![
                plan,
                Expression::Object(Vec::new()),
                Expression::Identifier(RECORD.to_owned()),
            ],
        }
        .boxed(),
    );
    imports.add(ImportedName::ItemCleanupPair);
    let result_type = TypeScriptType::generic(
        ITEM_CLEANUP_PAIR,
        type_without_selection_set(entrypoint, kind, &mut imports).wrap_vec(),
    );
    let items = TypeScriptItem::ExportDefault(Expression::Arrow(
        ArrowFunction {
            params: TypedName {
                name: RECORD.to_owned(),
                type_: record_type,
            }
            .wrap_vec(),
            return_type: None,
            body: Expression::As(
                AsExpression {
                    expression: executed,
                    type_: result_type,
                }
                .boxed(),
            ),
        }
        .boxed(),
    ))
    .wrap_vec();
    let path = ArtifactPath(artifact_path(entrypoint, ENTRYPOINT));
    TypeScriptModule {
        imports: import_statements(db, client, path.reference(), imports)?,
        path,
        items,
    }
    .wrap_ok()
}
