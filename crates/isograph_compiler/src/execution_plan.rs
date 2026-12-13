use std::collections::HashMap;

use common_lang_types::{
    Diagnostic, DiagnosticResult, EntityName, EntityNameAndSelectableName, SelectableName,
    SelectionName,
};
use indexmap::{IndexMap, IndexSet};
use nonempty::NonEmpty;
use pico::MemoRef;
use pico_macros::memo;
use prelude::{ErrClone, Postfix};

use crate::directive_set::field_directive_set;
use crate::field_declaration::{
    ReaderSelection, ReaderSelectionSet, SelectionArguments, field_declaration_diagnostic,
    selectable_reader_selection_set,
};
use crate::schema::{selectable_kind, selection_set_target};
use crate::validation::{SelectableKey, SelectionSetOnFieldWithoutTargetError};
use crate::{
    ClientId, CompilationProfile, IsographDb, SelectableDeclarationDirectiveSet, SelectableKind,
    field_declaration,
};

/// The target, directive set and variables of a `field` literal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeclaredField {
    pub target: DeclaredFieldTarget,
    pub directive_set: SelectableDeclarationDirectiveSet,
    pub variables: FieldVariables,
}

/// What a `field` literal points at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeclaredFieldTarget {
    /// The field is declared without `to`.
    Opaque,
    /// The first entity that the type after `to` names.
    To(EntityName),
}

/// Whether a `field` literal declares variables.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldVariables {
    NotDeclared,
    Declared,
}

/// The steps that run in order on one record. It mirrors `ExecutionPlan` in
/// `libs/isograph-runtime/src/executionPlan.ts`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecutionPlan(pub Vec<ExecutionPlanStep>);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecutionPlanStep {
    pub field: SelectableKey,
    pub directive_set: SelectableDeclarationDirectiveSet,
    /// The field's own braces, as positions in this plan's values. `None`: it has none.
    pub data: Option<PlanSelectionSet>,
    pub target: ExecutionPlanStepTarget,
}

/// What the field of a step points at, as `DeclaredFieldTarget` says it, with how readers
/// select it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExecutionPlanStepTarget {
    /// The field is declared without `to`. The step fills one position.
    Opaque,
    To(ToStep),
}

/// How the selection sets read on the record select a field declared with `to`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToStep {
    /// Only without braces. The step fills one position.
    WithoutSelectionSet,
    /// Only with braces. The step fills one position per selection set.
    WithSelectionSets(NestedPlan),
    /// Both. The step fills one position for the selection without braces, then one per
    /// selection set.
    WithAndWithoutSelectionSets(NestedPlan),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NestedPlan {
    /// The plan for each record the field leads to.
    pub steps: ExecutionPlan,
    /// The distinct braces readers wrote under the field, as positions in `steps`' values.
    pub selection_sets: NonEmpty<PlanSelectionSet>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanSelectionSet(pub Vec<PlanSelection>);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanSelection {
    pub alias: SelectionName,
    pub value_index: usize,
}

/// The target, directive set and variables of `field entity.selectable`. `Err` when the
/// field is not defined exactly once, when the type after `to` did not parse, or when the
/// directive list is not a directive set.
#[memo]
pub fn declared_field<TProfile: CompilationProfile>(
    db: &IsographDb<TProfile>,
    client: ClientId,
    entity: EntityName,
    selectable: SelectableName,
) -> DiagnosticResult<DeclaredField> {
    let field = EntityNameAndSelectableName {
        parent_entity_name: entity,
        selectable_name: selectable,
    };
    let target = match selectable_kind(db, client, entity, selectable)
        .clone_err()?
        .dereference()
    {
        SelectableKind::Opaque => DeclaredFieldTarget::Opaque,
        SelectableKind::To(target) => DeclaredFieldTarget::To(
            target.map_err(|error| Diagnostic::new(error.to_string(), None))?,
        ),
    };
    let directive_set = field_directive_set(db, client, field)
        .clone_err()?
        .dereference();
    let variables = match field_declaration(db, client, field)
        .as_ref()
        .map_err(|error| field_declaration_diagnostic(field, error.dereference()))?
        .declaration
        .variable_definitions
        .as_ref()
    {
        None => FieldVariables::NotDeclared,
        Some(_) => FieldVariables::Declared,
    };
    DeclaredField {
        target,
        directive_set,
        variables,
    }
    .wrap_ok()
}

/// The plan that constructs `entrypoint entity.selectable`. Its last step is the entrypoint's
/// field, which the entrypoint reads without braces.
#[memo]
pub fn entrypoint_execution_plan<TProfile: CompilationProfile>(
    db: &IsographDb<TProfile>,
    client: ClientId,
    entity: EntityName,
    selectable: SelectableName,
) -> DiagnosticResult<ExecutionPlan> {
    let fields = with_selection(
        db,
        client,
        IndexMap::new(),
        SelectableKey { entity, selectable },
        None,
    )?;
    let positions = ValuePositions::of(fields.reference());
    execution_plan(db, client, fields, positions.reference())
}

/// The plan for one record of `entity`, and each of `readers`, the selection sets read on
/// the record, as positions in the plan's values.
#[memo]
fn record_plan<TProfile: CompilationProfile>(
    db: &IsographDb<TProfile>,
    client: ClientId,
    entity: EntityName,
    readers: NonEmpty<MemoRef<ReaderSelectionSet>>,
) -> DiagnosticResult<NestedPlan> {
    let readers = readers.map(|reader| reader.lookup(db));
    let fields = readers
        .iter()
        .copied()
        .try_fold(IndexMap::new(), |fields, reader| {
            with_selection_set(db, client, entity, fields, reader)
        })?;
    let positions = ValuePositions::of(fields.reference());
    NestedPlan {
        steps: execution_plan(db, client, fields, positions.reference())?,
        selection_sets: readers.map(|reader| positions.selection_set(entity, reader)),
    }
    .wrap_ok()
}

/// A field that one record's plan has a step for.
struct StepField<'db> {
    directive_set: SelectableDeclarationDirectiveSet,
    /// The field's own braces. `None`: the declaration has none.
    data: Option<&'db ReaderSelectionSet>,
    selected: Selected<'db>,
}

/// How the selections read on one record select one field.
enum Selected<'db> {
    /// The field is declared without `to`.
    Opaque,
    To(ToSelected<'db>),
}

struct ToSelected<'db> {
    /// The entity of the records the field leads to.
    target: EntityName,
    braces: SelectedBraces<'db>,
}

/// The distinct braces written under a field, in the order the walk first meets them.
enum SelectedBraces<'db> {
    WithoutSelectionSet,
    WithSelectionSets(NonEmpty<&'db ReaderSelectionSet>),
    WithAndWithoutSelectionSets(NonEmpty<&'db ReaderSelectionSet>),
}

impl<'db> Selected<'db> {
    /// How one selection with `braces` selects `key`, a field that points at `target`.
    /// `Err` when the field is declared without `to` and the selection has braces.
    fn by_one_selection(
        key: SelectableKey,
        target: DeclaredFieldTarget,
        braces: Option<&'db ReaderSelectionSet>,
    ) -> DiagnosticResult<Self> {
        match target {
            DeclaredFieldTarget::Opaque => without_braces(key, braces).map(|()| Selected::Opaque),
            DeclaredFieldTarget::To(target) => Selected::To(ToSelected {
                target,
                braces: SelectedBraces::by_one_selection(braces),
            })
            .wrap_ok(),
        }
    }

    /// Adds one selection with `braces` of `key`, the field that `self` is of. `Err` when
    /// the field is declared without `to` and the selection has braces.
    fn select(
        &mut self,
        key: SelectableKey,
        braces: Option<&'db ReaderSelectionSet>,
    ) -> DiagnosticResult<()> {
        match self {
            Selected::Opaque => without_braces(key, braces),
            Selected::To(to) => {
                to.braces.select(braces);
                ().wrap_ok()
            }
        }
    }

    /// The values that the field's step fills, in the order of their positions. `None`: the
    /// value as the step constructs it. `Some`: that value read through those braces.
    fn values(&self) -> impl Iterator<Item = Option<&'db ReaderSelectionSet>> + '_ {
        let (without_braces, written) = match self {
            Selected::Opaque => (None.wrap_some(), None),
            Selected::To(to) => (to.braces.value_without_braces(), to.braces.written()),
        };
        without_braces.into_iter().chain(
            written
                .into_iter()
                .flatten()
                .map(|braces| braces.dereference().wrap_some()),
        )
    }
}

impl<'db> SelectedBraces<'db> {
    fn by_one_selection(braces: Option<&'db ReaderSelectionSet>) -> Self {
        match braces {
            None => SelectedBraces::WithoutSelectionSet,
            Some(braces) => SelectedBraces::WithSelectionSets(NonEmpty::new(braces)),
        }
    }

    /// Adds one selection with `braces`.
    fn select(&mut self, braces: Option<&'db ReaderSelectionSet>) {
        match braces {
            None => self.select_without_braces(),
            Some(braces) => self.select_with_braces(braces),
        }
    }

    fn select_without_braces(&mut self) {
        *self = match std::mem::replace(self, SelectedBraces::WithoutSelectionSet) {
            SelectedBraces::WithoutSelectionSet => SelectedBraces::WithoutSelectionSet,
            SelectedBraces::WithSelectionSets(written)
            | SelectedBraces::WithAndWithoutSelectionSets(written) => {
                SelectedBraces::WithAndWithoutSelectionSets(written)
            }
        };
    }

    fn select_with_braces(&mut self, braces: &'db ReaderSelectionSet) {
        match self {
            SelectedBraces::WithoutSelectionSet => {
                *self = SelectedBraces::WithAndWithoutSelectionSets(NonEmpty::new(braces));
            }
            SelectedBraces::WithSelectionSets(written)
            | SelectedBraces::WithAndWithoutSelectionSets(written) => {
                if !written.contains(&braces) {
                    written.push(braces);
                }
            }
        }
    }

    /// `Some` when a selection without braces selects the field. The value in it is the
    /// field's value as the step constructs it, which is `None`.
    fn value_without_braces(&self) -> Option<Option<&'db ReaderSelectionSet>> {
        match self {
            SelectedBraces::WithoutSelectionSet
            | SelectedBraces::WithAndWithoutSelectionSets(_) => None.wrap_some(),
            SelectedBraces::WithSelectionSets(_) => None,
        }
    }

    /// The braces written under the field. `None`: no selection of the field has braces.
    fn written(&self) -> Option<&NonEmpty<&'db ReaderSelectionSet>> {
        match self {
            SelectedBraces::WithoutSelectionSet => None,
            SelectedBraces::WithSelectionSets(written)
            | SelectedBraces::WithAndWithoutSelectionSets(written) => written.wrap_some(),
        }
    }
}

/// `Err` when `braces`, the braces of a selection of `field`, which is declared without
/// `to`, are `Some`.
fn without_braces(
    field: SelectableKey,
    braces: Option<&ReaderSelectionSet>,
) -> DiagnosticResult<()> {
    match braces {
        None => ().wrap_ok(),
        Some(_) => Diagnostic::new(
            SelectionSetOnFieldWithoutTargetError(field).to_string(),
            None,
        )
        .wrap_err(),
    }
}

/// `fields` after the selections of `selection_set`, a selection set on `entity`, in
/// order.
fn with_selection_set<'db, TProfile: CompilationProfile>(
    db: &'db IsographDb<TProfile>,
    client: ClientId,
    entity: EntityName,
    fields: IndexMap<SelectableKey, StepField<'db>>,
    selection_set: &'db ReaderSelectionSet,
) -> DiagnosticResult<IndexMap<SelectableKey, StepField<'db>>> {
    selection_set
        .0
        .iter()
        .try_fold(fields, |fields, selection| {
            let key = SelectableKey {
                entity,
                selectable: selection.name,
            };
            without_arguments(key, selection.arguments)?;
            with_selection(db, client, fields, key, selection.selection_set.as_ref())
        })
}

/// `fields` after one selection of `key` with `braces`. When `fields` has `key`, the
/// selection is added to how `key` is selected. Otherwise `key` is added after the fields
/// that its own braces select.
fn with_selection<'db, TProfile: CompilationProfile>(
    db: &'db IsographDb<TProfile>,
    client: ClientId,
    mut fields: IndexMap<SelectableKey, StepField<'db>>,
    key: SelectableKey,
    braces: Option<&'db ReaderSelectionSet>,
) -> DiagnosticResult<IndexMap<SelectableKey, StepField<'db>>> {
    if let Some(field) = fields.get_mut(key.reference()) {
        field.selected.select(key, braces)?;
        return fields.wrap_ok();
    }
    let declared = declared_field(db, client, key.entity, key.selectable).clone_err()?;
    without_variables(key, declared.variables)?;
    let data = selectable_reader_selection_set(db, client, key.entity, key.selectable)
        .clone_err()?
        .as_ref();
    let mut fields = match data {
        Some(data) => {
            field_does_not_select_itself(db, client, key.entity, key.selectable).clone_err()?;
            with_selection_set(db, client, key.entity, fields, data)?
        }
        None => fields,
    };
    fields.insert(
        key,
        StepField {
            directive_set: declared.directive_set,
            data,
            selected: Selected::by_one_selection(key, declared.target, braces)?,
        },
    );
    fields.wrap_ok()
}

/// `Err` when a selection of `field` passes arguments.
fn without_arguments(field: SelectableKey, arguments: SelectionArguments) -> DiagnosticResult<()> {
    match arguments {
        SelectionArguments::NotPassed => ().wrap_ok(),
        SelectionArguments::Passed => Diagnostic::new(
            format!(
                "A selection of `{field}` passes arguments, which execution plans do not support yet."
            ),
            None,
        )
        .wrap_err(),
    }
}

/// `Err` when `field` declares variables.
fn without_variables(field: SelectableKey, variables: FieldVariables) -> DiagnosticResult<()> {
    match variables {
        FieldVariables::NotDeclared => ().wrap_ok(),
        FieldVariables::Declared => Diagnostic::new(
            format!("`{field}` declares variables, which execution plans do not support yet."),
            None,
        )
        .wrap_err(),
    }
}

/// The fields that the braces of `field entity.selectable` select, at every depth, each
/// once.
#[memo]
fn fields_selected_by<TProfile: CompilationProfile>(
    db: &IsographDb<TProfile>,
    client: ClientId,
    entity: EntityName,
    selectable: SelectableName,
) -> DiagnosticResult<Vec<SelectableKey>> {
    let mut selected = IndexSet::new();
    selectable_reader_selection_set(db, client, entity, selectable)
        .clone_err()?
        .iter()
        .try_for_each(|selection_set| {
            push_selected_fields(db, client, entity, selection_set, &mut selected)
        })?;
    selected.into_iter().collect::<Vec<_>>().wrap_ok()
}

/// Pushes to `selected` each field that `selection_set`, a selection set on `parent`,
/// selects at any depth.
fn push_selected_fields<TProfile: CompilationProfile>(
    db: &IsographDb<TProfile>,
    client: ClientId,
    parent: EntityName,
    selection_set: &ReaderSelectionSet,
    selected: &mut IndexSet<SelectableKey>,
) -> DiagnosticResult<()> {
    selection_set.0.iter().try_for_each(|selection| {
        selected.insert(SelectableKey {
            entity: parent,
            selectable: selection.name,
        });
        match selection.selection_set.as_ref() {
            None => ().wrap_ok(),
            Some(nested) => push_selected_fields(
                db,
                client,
                selection_set_target(db, client, parent, selection.name)
                    .clone_err()?
                    .dereference(),
                nested,
                selected,
            ),
        }
    })
}

/// `Err` when the braces of `field entity.selectable` select the field, directly or through
/// the braces of the fields they select.
#[memo]
fn field_does_not_select_itself<TProfile: CompilationProfile>(
    db: &IsographDb<TProfile>,
    client: ClientId,
    entity: EntityName,
    selectable: SelectableName,
) -> DiagnosticResult<()> {
    let field = SelectableKey { entity, selectable };
    let mut reached = fields_selected_by(db, client, entity, selectable)
        .clone_err()?
        .iter()
        .copied()
        .collect::<IndexSet<_>>();
    let mut visited = 0;
    while let Some(next) = reached.get_index(visited).copied() {
        if next == field {
            return Diagnostic::new(
                format!("`{field}` selects itself, directly or through other fields."),
                None,
            )
            .wrap_err();
        }
        reached.extend(
            fields_selected_by(db, client, next.entity, next.selectable)
                .clone_err()?
                .iter()
                .copied(),
        );
        visited += 1;
    }
    ().wrap_ok()
}

/// One step for each of `fields`, the fields of one record's plan in step order.
/// `positions` are the positions of that plan's values.
fn execution_plan<TProfile: CompilationProfile>(
    db: &IsographDb<TProfile>,
    client: ClientId,
    fields: IndexMap<SelectableKey, StepField<'_>>,
    positions: &ValuePositions<'_>,
) -> DiagnosticResult<ExecutionPlan> {
    fields
        .into_iter()
        .map(|(key, field)| {
            ExecutionPlanStep {
                field: key,
                directive_set: field.directive_set,
                data: field
                    .data
                    .map(|data| positions.selection_set(key.entity, data)),
                target: step_target(db, client, field.selected)?,
            }
            .wrap_ok()
        })
        .collect::<DiagnosticResult<Vec<_>>>()
        .map(ExecutionPlan)
}

fn step_target<TProfile: CompilationProfile>(
    db: &IsographDb<TProfile>,
    client: ClientId,
    selected: Selected<'_>,
) -> DiagnosticResult<ExecutionPlanStepTarget> {
    match selected {
        Selected::Opaque => ExecutionPlanStepTarget::Opaque.wrap_ok(),
        Selected::To(to) => to_step(db, client, to).map(ExecutionPlanStepTarget::To),
    }
}

/// `to` as a step says it, with the plan for the records the field leads to when braces are
/// written under the field.
fn to_step<TProfile: CompilationProfile>(
    db: &IsographDb<TProfile>,
    client: ClientId,
    to: ToSelected<'_>,
) -> DiagnosticResult<ToStep> {
    let nested = |written: NonEmpty<&ReaderSelectionSet>| {
        record_plan(
            db,
            client,
            to.target,
            written.map(|braces| pico::intern_ref(db, braces)),
        )
        .clone_err()
        .cloned()
    };
    match to.braces {
        SelectedBraces::WithoutSelectionSet => ToStep::WithoutSelectionSet.wrap_ok(),
        SelectedBraces::WithSelectionSets(written) => {
            nested(written).map(ToStep::WithSelectionSets)
        }
        SelectedBraces::WithAndWithoutSelectionSets(written) => {
            nested(written).map(ToStep::WithAndWithoutSelectionSets)
        }
    }
}

/// What a selection reads: the value of `field`, as the field's step constructs it or through
/// braces a reader wrote under the field. A plan has one position for each.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct SelectedValue<'a> {
    field: SelectableKey,
    /// `None`: the selection has no braces.
    selection_set: Option<&'a ReaderSelectionSet>,
}

impl<'a> SelectedValue<'a> {
    /// What `selection`, in a selection set on `entity`, reads.
    fn of(entity: EntityName, selection: &'a ReaderSelection) -> Self {
        SelectedValue {
            field: SelectableKey {
                entity,
                selectable: selection.name,
            },
            selection_set: selection.selection_set.as_ref(),
        }
    }
}

/// The position of each value of one record's plan in the plan's values.
struct ValuePositions<'db>(HashMap<SelectedValue<'db>, usize>);

impl<'db> ValuePositions<'db> {
    /// The positions of the values that the steps of `fields`, in order, fill.
    fn of(fields: &IndexMap<SelectableKey, StepField<'db>>) -> Self {
        ValuePositions(
            fields
                .iter()
                .flat_map(|(key, field)| {
                    let field_key = key.dereference();
                    field
                        .selected
                        .values()
                        .map(move |selection_set| SelectedValue {
                            field: field_key,
                            selection_set,
                        })
                })
                .enumerate()
                .map(|(position, value)| (value, position))
                .collect(),
        )
    }

    /// `selection_set`, one of the selection sets on `entity` the plan was made for, as
    /// positions.
    fn selection_set(
        &self,
        entity: EntityName,
        selection_set: &ReaderSelectionSet,
    ) -> PlanSelectionSet {
        PlanSelectionSet(
            selection_set
                .0
                .iter()
                .map(|selection| PlanSelection {
                    alias: selection.alias,
                    value_index: self.0[SelectedValue::of(entity, selection).reference()],
                })
                .collect(),
        )
    }
}

#[cfg(test)]
mod tests {
    use common_lang_types::{
        Diagnostic, DiagnosticResult, EntityName, SelectableName, SelectionName,
    };
    use intern::string_key::Intern;
    use nonempty::{NonEmpty, nonempty};
    use prelude::{ErrClone, Postfix};

    use super::{
        DeclaredField, DeclaredFieldTarget, ExecutionPlan, ExecutionPlanStep,
        ExecutionPlanStepTarget, FieldVariables, NestedPlan, PlanSelection, PlanSelectionSet,
        ToStep, declared_field, entrypoint_execution_plan, record_plan,
    };
    use crate::field_declaration::{ReaderSelectionSet, selectable_reader_selection_set};
    use crate::test_profile::{DEMO, DEMO_ENTRYPOINT, TestProfile};
    use crate::validation::{SelectableKey, SelectionSetOnFieldWithoutTargetError};
    use crate::{
        ClientId, DisposableDirectiveParameters, DisposableDirectiveSet, EmptyDirectiveSet,
        FileMembership, IncludeFile, IsographDb, SelectableDeclarationDirectiveSet,
    };

    const CLIENT: ClientId = ClientId(1);

    const NO_DIRECTIVE: SelectableDeclarationDirectiveSet =
        SelectableDeclarationDirectiveSet::None(EmptyDirectiveSet {});

    const DISPOSABLE: SelectableDeclarationDirectiveSet =
        SelectableDeclarationDirectiveSet::Disposable(DisposableDirectiveSet {
            disposable: DisposableDirectiveParameters {},
        });

    const SOURCE_FILE: FileMembership = FileMembership {
        source_file: IncludeFile::Include,
    };

    fn db_with(files: &[(&str, &str)]) -> IsographDb<TestProfile> {
        let mut db = IsographDb::<TestProfile>::default();
        for (path, contents) in files {
            db.insert_disk_file(
                path.intern().to(),
                SOURCE_FILE,
                contents.dereference().to_owned(),
            );
        }
        db
    }

    fn key(entity: &str, selectable: &str) -> SelectableKey {
        SelectableKey {
            entity: entity.intern().to::<EntityName>(),
            selectable: selectable.intern().to::<SelectableName>(),
        }
    }

    fn plan_of(
        db: &IsographDb<TestProfile>,
        entrypoint: SelectableKey,
    ) -> DiagnosticResult<ExecutionPlan> {
        entrypoint_execution_plan(db, CLIENT, entrypoint.entity, entrypoint.selectable)
            .clone_err()
            .cloned()
    }

    fn page_plan(sources: &str) -> DiagnosticResult<ExecutionPlan> {
        let db = db_with(&[("src/a.ts", sources)]);
        plan_of(db.reference(), key("Query", "Page"))
    }

    fn message(message: &str) -> Diagnostic {
        Diagnostic::new(message.to_owned(), None)
    }

    fn select(alias: &str, value_index: usize) -> PlanSelection {
        PlanSelection {
            alias: alias.intern().to::<SelectionName>(),
            value_index,
        }
    }

    fn selections(selections: Vec<PlanSelection>) -> PlanSelectionSet {
        PlanSelectionSet(selections)
    }

    fn opaque(
        field: SelectableKey,
        directive_set: SelectableDeclarationDirectiveSet,
        data: Option<PlanSelectionSet>,
    ) -> ExecutionPlanStep {
        ExecutionPlanStep {
            field,
            directive_set,
            data,
            target: ExecutionPlanStepTarget::Opaque,
        }
    }

    fn to(
        field: SelectableKey,
        directive_set: SelectableDeclarationDirectiveSet,
        data: Option<PlanSelectionSet>,
        to: ToStep,
    ) -> ExecutionPlanStep {
        ExecutionPlanStep {
            field,
            directive_set,
            data,
            target: ExecutionPlanStepTarget::To(to),
        }
    }

    fn nested(
        steps: Vec<ExecutionPlanStep>,
        selection_sets: NonEmpty<PlanSelectionSet>,
    ) -> NestedPlan {
        NestedPlan {
            steps: ExecutionPlan(steps),
            selection_sets,
        }
    }

    /// The step of `field` in `plan`.
    fn step(plan: &ExecutionPlan, field: SelectableKey) -> &ExecutionPlanStep {
        plan.0
            .iter()
            .find(|step| step.field == field)
            .expect("the fixture's plan has a step for the field")
    }

    /// The fields of the steps of `plan`, in step order.
    fn fields(plan: &ExecutionPlan) -> impl Iterator<Item = SelectableKey> {
        plan.0.iter().map(|step| step.field)
    }

    /// The plan under `step`, whose field the fixture selects with braces.
    fn nested_under(step: &ExecutionPlanStep) -> &NestedPlan {
        match step.target.reference() {
            ExecutionPlanStepTarget::To(
                ToStep::WithSelectionSets(nested) | ToStep::WithAndWithoutSelectionSets(nested),
            ) => nested,
            ExecutionPlanStepTarget::Opaque
            | ExecutionPlanStepTarget::To(ToStep::WithoutSelectionSet) => {
                panic!("the fixture selects {} with braces", step.field)
            }
        }
    }

    fn demo_plan() -> ExecutionPlan {
        let db = db_with(&[("src/HomePage.tsx", DEMO), ("src/App.tsx", DEMO_ENTRYPOINT)]);
        plan_of(db.reference(), key("Query", "HomePage")).expect("the demo's plan derives")
    }

    #[test]
    fn the_steps_of_a_record_are_in_the_order_in_which_its_fields_are_first_read() {
        let plan = demo_plan();
        assert_eq!(
            fields(plan.reference()).collect::<Vec<_>>(),
            [
                key("Query", "user"),
                key("Query", "Header"),
                key("Query", "HomePage"),
            ]
        );
        let user = nested_under(step(plan.reference(), key("Query", "user")));
        assert_eq!(
            fields(user.steps.reference()).collect::<Vec<_>>(),
            [
                key("User", "email"),
                key("User", "name"),
                key("User", "bestFriendId"),
                key("User", "bestFriend"),
                key("User", "friends"),
            ]
        );
    }

    #[test]
    fn a_selection_reads_the_position_that_its_fields_step_fills() {
        let plan = demo_plan();
        let user = nested_under(step(plan.reference(), key("Query", "user")));
        assert_eq!(
            user.selection_sets,
            nonempty![
                selections(vec![select("email", 0), select("name", 2)]),
                selections(vec![
                    select("name", 1),
                    select("bestFriend", 4),
                    select("friends", 5),
                ]),
            ]
        );
        assert_eq!(
            step(user.steps.reference(), key("User", "bestFriend")).data,
            selections(vec![select("bestFriendId", 3)]).wrap_some()
        );
        assert_eq!(
            step(plan.reference(), key("Query", "Header")).data,
            selections(vec![select("user", 0)]).wrap_some()
        );
        assert_eq!(
            step(plan.reference(), key("Query", "HomePage")).data,
            selections(vec![select("Header", 2), select("user", 1)]).wrap_some()
        );
    }

    #[test]
    fn braces_inside_braces_have_a_nested_plan_at_each_depth() {
        let plan = demo_plan();
        let user = nested_under(step(plan.reference(), key("Query", "user")));
        assert_eq!(
            step(user.steps.reference(), key("User", "name")).target,
            ExecutionPlanStepTarget::To(ToStep::WithAndWithoutSelectionSets(nested(
                vec![to(
                    key("Name", "asString"),
                    NO_DIRECTIVE,
                    None,
                    ToStep::WithSelectionSets(nested(
                        vec![to(
                            key("String", "uppercase"),
                            NO_DIRECTIVE,
                            None,
                            ToStep::WithoutSelectionSet,
                        )],
                        nonempty![selections(vec![select("uppercase", 0)])],
                    )),
                )],
                nonempty![selections(vec![select("asString", 0)])],
            )))
        );
    }

    #[test]
    fn a_step_has_the_directive_set_of_its_field() {
        let plan = demo_plan();
        assert_eq!(
            step(plan.reference(), key("Query", "user")).directive_set,
            DISPOSABLE
        );
        assert_eq!(
            step(plan.reference(), key("Query", "HomePage")).directive_set,
            NO_DIRECTIVE
        );
    }

    #[test]
    fn one_field_selected_on_two_records_has_a_step_in_each_nested_plan() {
        let plan = demo_plan();
        let user = nested_under(step(plan.reference(), key("Query", "user")));
        for field in [key("User", "bestFriend"), key("User", "friends")] {
            let nested = nested_under(step(user.steps.reference(), field));
            assert_eq!(
                fields(nested.steps.reference()).collect::<Vec<_>>(),
                [key("User", "name")],
                "{field}"
            );
        }
    }

    #[test]
    fn a_field_with_empty_braces_has_an_empty_selection_set() {
        let sources = "iso(`entity Query`) iso(`field Query.Page {}`) iso(`entrypoint Query.Page`)";
        let db = db_with(&[("src/a.ts", sources)]);
        let page = key("Query", "Page");
        let plan = plan_of(db.reference(), page).expect("the fixture's plan derives");
        assert_eq!(
            step(plan.reference(), page).data,
            selections(vec![]).wrap_some()
        );
    }

    #[test]
    fn a_field_whose_braces_select_a_field_that_is_not_defined_is_declared() {
        let db = db_with(&[(
            "src/a.ts",
            "iso(`entity Query`) iso(`field Query.Page @disposable { nope }`)",
        )]);
        let page = key("Query", "Page");
        assert_eq!(
            declared_field(db.reference(), CLIENT, page.entity, page.selectable)
                .clone_err()
                .copied(),
            DeclaredField {
                target: DeclaredFieldTarget::Opaque,
                directive_set: DISPOSABLE,
                variables: FieldVariables::NotDeclared,
            }
            .wrap_ok()
        );
    }

    #[test]
    fn a_field_with_to_selected_only_without_braces_fills_one_position() {
        let plan = page_plan(
            "iso(`entity Query`) iso(`entity User`) iso(`field Query.user to User`) iso(`field Query.other`) iso(`field Query.Page { user, other }`)",
        )
        .expect("the fixture's plan derives");
        assert_eq!(
            step(plan.reference(), key("Query", "user")).target,
            ExecutionPlanStepTarget::To(ToStep::WithoutSelectionSet)
        );
        assert_eq!(
            step(plan.reference(), key("Query", "Page")).data,
            selections(vec![select("user", 0), select("other", 1)]).wrap_some()
        );
    }

    /// The plan of `Query.Page`, with `Query.user to User`, `User.name` and `page`, the
    /// literal of `Query.Page`.
    fn page_plan_with_user(page: &str) -> ExecutionPlan {
        page_plan(
            [
                "iso(`entity Query`) iso(`entity User`) iso(`field Query.user to User`) iso(`field User.name`)",
                page,
            ]
            .join(" ")
            .as_str(),
        )
        .expect("the fixture's plan derives")
    }

    /// `User.name` selected by one selection set, `{ name }`.
    fn opaque_user_name() -> NestedPlan {
        nested(
            vec![opaque(key("User", "name"), NO_DIRECTIVE, None)],
            nonempty![selections(vec![select("name", 0)])],
        )
    }

    #[test]
    fn a_field_with_to_selected_only_with_braces_fills_one_position_per_selection_set() {
        let plan = page_plan_with_user("iso(`field Query.Page { user { name } }`)");
        assert_eq!(
            step(plan.reference(), key("Query", "user")).target,
            ExecutionPlanStepTarget::To(ToStep::WithSelectionSets(opaque_user_name()))
        );
        assert_eq!(
            step(plan.reference(), key("Query", "Page")).data,
            selections(vec![select("user", 0)]).wrap_some()
        );
    }

    #[test]
    fn a_field_with_to_selected_with_and_without_braces_fills_the_position_without_braces_first() {
        let cases = [
            (
                "iso(`field Query.Page { user, me: user { name } }`)",
                selections(vec![select("user", 0), select("me", 1)]),
            ),
            (
                "iso(`field Query.Page { me: user { name }, user }`)",
                selections(vec![select("me", 1), select("user", 0)]),
            ),
        ];
        for (page, data) in cases {
            let plan = page_plan_with_user(page);
            assert_eq!(
                step(plan.reference(), key("Query", "user")).target,
                ExecutionPlanStepTarget::To(
                    ToStep::WithAndWithoutSelectionSets(opaque_user_name())
                ),
                "{page}"
            );
            assert_eq!(
                step(plan.reference(), key("Query", "Page")).data,
                data.wrap_some(),
                "{page}"
            );
        }
    }

    const USER_WITH_CARD_AND_BEST_FRIEND: &str = "iso(`entity Query`) iso(`entity User`) iso(`field Query.user to User`) iso(`field User.name`) iso(`field User.email`) iso(`field User.bestFriend to User`) iso(`field User.Card { bestFriend { email } }`)";

    /// The braces of `field entity.selectable`.
    fn braces_of(db: &IsographDb<TestProfile>, field: SelectableKey) -> &ReaderSelectionSet {
        selectable_reader_selection_set(db, CLIENT, field.entity, field.selectable)
            .clone_err()
            .expect("the fixture defines the field once")
            .as_ref()
            .expect("the fixture's field has braces")
    }

    /// The selection sets under `User.bestFriend` in the plan of one `User` record that the
    /// braces of `Query.Reader` are read on.
    fn selection_sets_under_best_friend(reader: &str) -> NonEmpty<PlanSelectionSet> {
        let db = db_with(&[(
            "src/a.ts",
            [USER_WITH_CARD_AND_BEST_FRIEND, reader].join(" ").as_str(),
        )]);
        let readers = NonEmpty::new(pico::intern_ref(
            db.reference(),
            braces_of(db.reference(), key("Query", "Reader")),
        ));
        let record = record_plan(db.reference(), CLIENT, "User".intern().to(), readers)
            .clone_err()
            .expect("the fixture's plan derives");
        nested_under(step(record.steps.reference(), key("User", "bestFriend")))
            .selection_sets
            .clone()
    }

    #[test]
    fn braces_of_a_reader_and_of_a_field_under_one_field_are_in_the_order_the_walk_meets_them() {
        assert_eq!(
            selection_sets_under_best_friend(
                "iso(`field Query.Reader { Card, bestFriend { name } }`)"
            ),
            nonempty![
                selections(vec![select("email", 0)]),
                selections(vec![select("name", 1)]),
            ]
        );
        assert_eq!(
            selection_sets_under_best_friend(
                "iso(`field Query.Reader { bestFriend { name }, Card }`)"
            ),
            nonempty![
                selections(vec![select("name", 0)]),
                selections(vec![select("email", 1)]),
            ]
        );
    }

    #[test]
    fn a_record_plan_has_one_selection_set_for_each_reader() {
        let db = db_with(&[(
            "src/a.ts",
            [
                USER_WITH_CARD_AND_BEST_FRIEND,
                "iso(`field Query.First { name, email }`) iso(`field Query.Second { email }`)",
            ]
            .join(" ")
            .as_str(),
        )]);
        let reader = |name: &str| {
            pico::intern_ref(
                db.reference(),
                braces_of(db.reference(), key("Query", name)),
            )
        };
        let record = record_plan(
            db.reference(),
            CLIENT,
            "User".intern().to(),
            nonempty![reader("First"), reader("Second")],
        )
        .clone_err()
        .expect("the fixture's plan derives");
        assert_eq!(
            record.selection_sets,
            nonempty![
                selections(vec![select("name", 0), select("email", 1)]),
                selections(vec![select("email", 1)]),
            ]
        );
    }

    const USER_WITH_NAME_AND_EMAIL: &str = "iso(`entity Query`) iso(`entity User`) iso(`field Query.user to User`) iso(`field User.name`) iso(`field User.email`)";

    /// The plan of `Query.Page`, with `USER_WITH_NAME_AND_EMAIL` and `readers`, the literals
    /// of `Query.Page` and of the fields it selects.
    fn page_plan_with_readers(readers: &str) -> ExecutionPlan {
        page_plan([USER_WITH_NAME_AND_EMAIL, readers].join(" ").as_str())
            .expect("the fixture's plan derives")
    }

    /// The selection sets under the step of `Query.user` in `plan`.
    fn selection_sets_under_user(plan: &ExecutionPlan) -> &NonEmpty<PlanSelectionSet> {
        nested_under(step(plan, key("Query", "user")))
            .selection_sets
            .reference()
    }

    #[test]
    fn two_readers_with_equal_braces_share_one_selection_set() {
        let plan = page_plan_with_readers(
            "iso(`field Query.A { user { name } }`) iso(`field Query.B { user { name } }`) iso(`field Query.Page { A, B }`)",
        );
        assert_eq!(
            selection_sets_under_user(plan.reference()),
            nonempty![selections(vec![select("name", 0)])].reference()
        );
        for reader in ["A", "B"] {
            assert_eq!(
                step(plan.reference(), key("Query", reader)).data,
                selections(vec![select("user", 0)]).wrap_some(),
                "{reader}"
            );
        }
    }

    #[test]
    fn two_readers_with_the_same_selections_in_another_order_get_two_selection_sets() {
        let plan = page_plan_with_readers(
            "iso(`field Query.A { user { name, email } }`) iso(`field Query.B { user { email, name } }`) iso(`field Query.Page { A, B }`)",
        );
        assert_eq!(
            selection_sets_under_user(plan.reference()),
            nonempty![
                selections(vec![select("name", 0), select("email", 1)]),
                selections(vec![select("email", 1), select("name", 0)]),
            ]
            .reference()
        );
        assert_eq!(
            step(plan.reference(), key("Query", "A")).data,
            selections(vec![select("user", 0)]).wrap_some()
        );
        assert_eq!(
            step(plan.reference(), key("Query", "B")).data,
            selections(vec![select("user", 1)]).wrap_some()
        );
    }

    #[test]
    fn a_selection_with_an_alias_reads_under_the_alias() {
        let plan =
            page_plan_with_readers("iso(`field Query.Page { me: user { fullName: name } }`)");
        assert_eq!(
            selection_sets_under_user(plan.reference()),
            nonempty![selections(vec![select("fullName", 0)])].reference()
        );
        assert_eq!(
            step(plan.reference(), key("Query", "Page")).data,
            selections(vec![select("me", 0)]).wrap_some()
        );
    }

    #[test]
    fn a_field_that_reaches_itself_is_a_cycle() {
        assert_eq!(
            page_plan(
                "iso(`entity Query`) iso(`entity User`) iso(`field Query.user to User`) iso(`field User.bestFriend to User`) iso(`field User.Card { bestFriend { Card } }`) iso(`field Query.Page { user { Card } }`)",
            ),
            message("`User.Card` selects itself, directly or through other fields.").wrap_err()
        );
    }

    #[test]
    fn a_cycle_names_the_first_field_in_step_order_that_selects_itself() {
        assert_eq!(
            page_plan(
                "iso(`entity Query`) iso(`field Query.Page { First }`) iso(`field Query.First { Second }`) iso(`field Query.Second { Second }`)",
            ),
            message("`Query.Second` selects itself, directly or through other fields.").wrap_err()
        );
        assert_eq!(
            page_plan(
                "iso(`entity Query`) iso(`field Query.Page { A }`) iso(`field Query.A { B, C }`) iso(`field Query.B { D }`) iso(`field Query.D { B }`) iso(`field Query.C { A }`)",
            ),
            message("`Query.A` selects itself, directly or through other fields.").wrap_err()
        );
    }

    #[test]
    fn unsupported_constructs_are_field_errors() {
        let cases = [
            (
                "iso(`field Query.Page($id: ID!) { user }`)",
                "`Query.Page` declares variables, which execution plans do not support yet.",
            ),
            (
                "iso(`field Query.Page { user(id: 1) }`)",
                "A selection of `Query.user` passes arguments, which execution plans do not support yet.",
            ),
        ];
        for (page, error) in cases {
            assert_eq!(
                page_plan(
                    [
                        "iso(`entity Query`) iso(`entity User`) iso(`field Query.user to User`)",
                        page,
                    ]
                    .join(" ")
                    .as_str(),
                ),
                message(error).wrap_err(),
                "{page}"
            );
        }
    }

    #[test]
    fn a_second_selection_of_a_field_that_passes_arguments_is_an_error() {
        assert_eq!(
            page_plan(
                "iso(`entity Query`) iso(`entity User`) iso(`field Query.user to User`) iso(`field Query.Page { user, again: user(id: 1) }`)",
            ),
            message(
                "A selection of `Query.user` passes arguments, which execution plans do not support yet."
            )
            .wrap_err()
        );
    }

    #[test]
    fn a_broken_field_the_entrypoint_does_not_reach_does_not_fail_the_plan() {
        let unreached = [
            "iso(`field Query.Other @updatable`)",
            "iso(`field Query.Other($id: ID!)`)",
            "iso(`field Query.Other { nope }`)",
        ];
        for other in unreached {
            assert_eq!(
                page_plan(
                    ["iso(`entity Query`) iso(`field Query.Page`)", other]
                        .join(" ")
                        .as_str(),
                )
                .map(|plan| fields(plan.reference()).collect::<Vec<_>>()),
                key("Query", "Page").wrap_vec().wrap_ok(),
                "{other}"
            );
        }
    }

    #[test]
    fn braces_under_a_field_without_to_are_an_error() {
        assert_eq!(
            page_plan(
                "iso(`entity Query`) iso(`field Query.name`) iso(`field Query.Page { name { length } }`)",
            ),
            message(
                SelectionSetOnFieldWithoutTargetError(key("Query", "name"))
                    .to_string()
                    .as_str()
            )
            .wrap_err()
        );
    }

    #[test]
    fn an_entrypoint_on_a_field_declared_with_to_selects_it_without_a_selection_set() {
        let db = db_with(&[(
            "src/a.ts",
            "iso(`entity Query`) iso(`entity User`) iso(`field Query.user to User`) iso(`entrypoint Query.user`)",
        )]);
        let user = key("Query", "user");
        let plan = plan_of(db.reference(), user).expect("the fixture's plan derives");
        assert_eq!(
            step(plan.reference(), user).target,
            ExecutionPlanStepTarget::To(ToStep::WithoutSelectionSet)
        );
    }

    #[test]
    fn an_entrypoint_on_a_field_declared_without_to_has_an_opaque_last_step() {
        let db = db_with(&[(
            "src/a.ts",
            "iso(`entity Query`) iso(`field Query.Page`) iso(`entrypoint Query.Page`)",
        )]);
        let plan =
            plan_of(db.reference(), key("Query", "Page")).expect("the fixture's plan derives");
        assert_eq!(
            plan.0.last().map(|step| (step.field, step.target.clone())),
            (key("Query", "Page"), ExecutionPlanStepTarget::Opaque).wrap_some()
        );
    }

    #[test]
    fn an_entrypoint_on_a_field_that_is_not_defined_is_a_lookup_error() {
        let db = db_with(&[(
            "src/a.ts",
            "iso(`entity Query`) iso(`entrypoint Query.nope`)",
        )]);
        assert_eq!(
            plan_of(db.reference(), key("Query", "nope")),
            message("Field `Query.nope` is not defined.").wrap_err()
        );
    }
}
