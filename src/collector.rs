use std::borrow::Cow;
use std::collections::BTreeMap;
use std::panic::UnwindSafe;

use ruff_python_ast::{
    self as ast, visitor::source_order, visitor::source_order::SourceOrderVisitor,
};
use ruff_text_size::Ranged;
use ty_python_core::ProgramFile;
use ty_python_core::definition::{Definition, DefinitionKind};
use ty_python_core::place::ScopedPlaceId;
use ty_python_core::scope::{FileScopeId, NodeWithScopeKind, ScopeKind};
use ty_python_core::semantic_index;
use ty_python_core::symbol::ScopedSymbolId;
use ty_python_semantic::types::call::CallArguments;
use ty_python_semantic::types::call::bind::CheckTypesMode;
use ty_python_semantic::types::constraints::ConstraintSetBuilder;
use ty_python_semantic::types::definition_resolution::{
    find_symbol_in_scope, resolve_definition, user_visible_definitions,
};
use ty_python_semantic::types::display::qualified_name_components_from_scope;
use ty_python_semantic::types::signatures::{ConcatenateTail, ParametersKind};
use ty_python_semantic::types::{ParameterKind, ProgramEnvironment, Type, TypeContext};
use ty_python_semantic::types::{binding_type, inferred_declaration};
use ty_python_semantic::{
    Db, HasDefinition, HasType, ImportAliasResolution, ResolvedDefinition, SemanticModel,
    definitions_for_attribute, definitions_for_name,
};

use crate::protocol::{
    BindingInfo, CallSignatureInfo, NodeAttribution, ParameterInfo, SymbolId, SymbolInfo,
    TypeDescriptor, TypeId,
};
use crate::registry::TypeRegistry;
use crate::symbols::SymbolRegistry;

/// Runs `f`, converting a panic inside ty's inference into an error message.
///
/// ty's inference panics on some inputs (e.g. astral-sh/ty#4454), and one such file
/// must not cost a session the results it holds for every other file. Salsa
/// cancellations keep unwinding: they signal that the revision is gone, so the
/// result would be meaningless.
pub fn catch_collect<R>(path: &str, f: impl FnOnce() -> R + UnwindSafe) -> Result<R, String> {
    ruff_db::panic::catch_unwind(f).map_err(|error| {
        match error.payload.downcast_ref::<salsa::Cancelled>() {
            None | Some(salsa::Cancelled::PropagatedPanic) => {}
            Some(_) => error.resume_unwind(),
        }
        error.to_diagnostic_message(Some(path))
    })
}

fn only_definition<'db>(resolved: ResolvedDefinition<'db>) -> Option<Definition<'db>> {
    match resolved {
        ResolvedDefinition::Definition(definition) => Some(definition),
        _ => None,
    }
}

pub struct CollectionResult {
    pub nodes: Vec<NodeAttribution>,
    pub new_types: BTreeMap<TypeId, TypeDescriptor>,
    /// Present under `BindingMode::Symbols`.
    pub new_symbols: Option<BTreeMap<SymbolId, SymbolInfo>>,
}

/// Which `binding`, if any, a reference carries.
pub enum BindingMode<'a> {
    Off,
    /// Module and qualified name, on name and attribute references.
    Named,
    /// A session-stable symbol id, on name and attribute references and on
    /// parameter declarations.
    Symbols(&'a mut SymbolRegistry),
}

pub fn collect_types<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    registry: &mut TypeRegistry<'db>,
    bindings: BindingMode<'_>,
) -> CollectionResult {
    let ast = ruff_db::parsed::parsed_module(db, file.python_file(db)).load(db);

    let mut collector = TypeCollector {
        model: SemanticModel::new(db, file),
        // Resolved up front: the environment is cloned per call expression, and a
        // clone carries the resolution only if it has already happened.
        env: ProgramEnvironment::from_program(file.program(db)),
        db,
        registry,
        bindings,
        nodes: Vec::new(),
    };

    collector.visit_body(ast.suite());

    let new_types = collector.registry.drain_new_types();
    let new_symbols = match &mut collector.bindings {
        BindingMode::Symbols(symbols) => Some(symbols.drain_new_symbols()),
        _ => None,
    };

    CollectionResult {
        nodes: collector.nodes,
        new_types,
        new_symbols,
    }
}

struct TypeCollector<'db, 'reg, 'sym> {
    model: SemanticModel<'db>,
    env: ProgramEnvironment<'db>,
    db: &'db dyn Db,
    registry: &'reg mut TypeRegistry<'db>,
    bindings: BindingMode<'sym>,
    nodes: Vec<NodeAttribution>,
}

impl<'db> TypeCollector<'db, '_, '_> {
    fn record_node(
        &mut self,
        node_kind: &'static str,
        range: ruff_text_size::TextRange,
        type_id: Option<TypeId>,
    ) {
        self.record_binding_node(node_kind, range, type_id, None);
    }

    fn record_binding_node(
        &mut self,
        node_kind: &'static str,
        range: ruff_text_size::TextRange,
        type_id: Option<TypeId>,
        binding: Option<BindingInfo>,
    ) {
        self.nodes.push(NodeAttribution {
            start: range.start().into(),
            end: range.end().into(),
            node_kind: Cow::Borrowed(node_kind),
            type_id,
            call_signature: None,
            binding,
        });
    }

    fn record_call_node(
        &mut self,
        range: ruff_text_size::TextRange,
        type_id: Option<TypeId>,
        call_signature: Option<CallSignatureInfo>,
    ) {
        self.nodes.push(NodeAttribution {
            start: range.start().into(),
            end: range.end().into(),
            node_kind: Cow::Borrowed("ExprCall"),
            type_id,
            call_signature,
            binding: None,
        });
    }

    fn record_expr_node(
        &mut self,
        node_kind: &'static str,
        expr: &ast::Expr,
        inferred: Option<Type<'db>>,
        type_id: Option<TypeId>,
    ) {
        let binding = match self.bindings {
            BindingMode::Off => None,
            BindingMode::Named => self
                .binding_definition(expr, inferred)
                .and_then(|definition| self.named_binding(definition)),
            BindingMode::Symbols(_) => self
                .binding_definition(expr, inferred)
                .and_then(|definition| self.symbol_binding(definition)),
        };
        self.record_binding_node(node_kind, expr.range(), type_id, binding);
    }

    /// Resolves a reference to the definition that binds it, through re-export chains.
    fn binding_definition(
        &self,
        expr: &ast::Expr,
        inferred: Option<Type<'db>>,
    ) -> Option<Definition<'db>> {
        let candidates: Vec<Definition<'db>> = match expr {
            ast::Expr::Name(name) => self.definitions_reaching(name),
            ast::Expr::Attribute(attribute) => definitions_for_attribute(&self.model, attribute),
            _ => return None,
        }
        .into_iter()
        .filter_map(only_definition)
        .collect();

        if matches!(self.bindings, BindingMode::Symbols(_))
            && let Some(created) = self.definition_created_at(expr, &candidates)
        {
            return Some(created);
        }

        // A symbol another module binds under `if sys.platform == ...` reaches here as
        // one definition per branch, in source order and unfiltered by reachability.
        // The live branch is the one matching the type this file binds the symbol to,
        // which every reference shares. A lone candidate is the answer already,
        // whatever its type.
        let matched = self
            .bound_types_here(expr)
            .unwrap_or_else(|| vec![inferred]);
        match candidates.as_slice() {
            [definition] => Some(*definition),
            _ => candidates
                .iter()
                .copied()
                .find(|definition| {
                    let types = self.reference_types_of(*definition);
                    matched.iter().any(|ty| types.contains(ty))
                })
                .or_else(|| candidates.first().copied()),
        }
    }

    /// The definition an assignment, loop, `with` or walrus target creates, so that
    /// the target and the reads it reaches share one symbol. Matching by type would
    /// pick an earlier binding of the name whose type the scope also holds, as an
    /// unfollowed import's `Unknown` always is.
    fn definition_created_at(
        &self,
        expr: &ast::Expr,
        candidates: &[Definition<'db>],
    ) -> Option<Definition<'db>> {
        let db = self.db;
        let ast::Expr::Name(name) = expr else {
            return None;
        };
        if !name.ctx.is_store() {
            return None;
        }
        let module = ruff_db::parsed::parsed_module(db, self.model.python_file()).load(db);
        candidates.iter().copied().find(|definition| {
            definition.program_file(db) == self.model.program_file()
                && definition.kind(db).target_range(&module) == name.range()
        })
    }

    fn named_binding(&self, definition: Definition<'db>) -> Option<BindingInfo> {
        let db = self.db;
        Some(BindingInfo::Named {
            defined_in: module_name_of(db, &self.env, definition.file(db))?,
            qualified_name: self.qualified_name_of(definition)?,
        })
    }

    /// The variable `definition` assigns. A definition of an attribute
    /// (`self.x = ...`) assigns a member rather than a variable and has none.
    fn symbol_binding(&mut self, definition: Definition<'db>) -> Option<BindingInfo> {
        let db = self.db;
        let place = definition.place(db);
        let ScopedPlaceId::Symbol(symbol) = place else {
            return None;
        };
        let env = &self.env;
        let BindingMode::Symbols(symbols) = &mut self.bindings else {
            return None;
        };
        // `resolve_definition` follows every import it can, so one reaching here it could not.
        let unfollowed_import = definition.kind(db).is_import();
        let (scope, symbol) = owning_symbol(db, definition, symbol);
        let key = (
            definition.file(db),
            scope,
            ScopedPlaceId::Symbol(symbol),
            unfollowed_import,
        );
        let symbol_id = symbols.intern(key, || {
            describe_symbol(db, env, definition, scope, symbol, unfollowed_import)
        });
        Some(BindingInfo::Symbol { symbol_id })
    }

    /// Parameter declarations carry a binding only under `BindingMode::Symbols`, so
    /// a client can give the declaration and its uses one variable.
    fn parameter_binding(&mut self, parameter: &ast::Parameter) -> Option<BindingInfo> {
        if !matches!(self.bindings, BindingMode::Symbols(_)) {
            return None;
        }
        let definition = parameter.definition(&self.model);
        self.symbol_binding(definition)
    }

    /// The definitions whose value this use of `name` can read, followed through imports.
    fn definitions_reaching(&self, name: &ast::ExprName) -> Vec<ResolvedDefinition<'db>> {
        let db = self.db;
        let reaching = self
            .model
            .reaching_definitions(name)
            .filter(|resolution| !resolution.crosses_scope_declaration())
            .map(|resolution| {
                user_visible_definitions(db, resolution.definitions().iter().copied())
            })
            .unwrap_or_default();
        if reaching.is_empty() {
            // A builtin, an assignment target, or a name no binding reaches. Also a
            // `global` or `nonlocal` name, whose assignments in this scope would be
            // qualified by this scope rather than the one that owns the name.
            return definitions_for_name(
                &self.model,
                name.id.as_str(),
                name.into(),
                ImportAliasResolution::ResolveAliases,
            );
        }
        reaching
            .into_iter()
            .flat_map(|definition| {
                resolve_definition(
                    db,
                    &self.env,
                    definition,
                    Some(name.id.as_str()),
                    ImportAliasResolution::ResolveAliases,
                )
            })
            .collect()
    }

    /// The types the name carries at its binding in the reference's own scope, which
    /// narrowing at the reference cannot reach.
    ///
    /// `None` where that scope does not bind it — a builtin, or a name from an
    /// enclosing scope.
    fn bound_types_here(&self, expr: &ast::Expr) -> Option<Vec<Option<Type<'db>>>> {
        let db = self.db;
        let ast::Expr::Name(name) = expr else {
            return None;
        };
        let scope = self
            .model
            .scope(name.into())?
            .to_scope_id(db, self.model.program_file());
        let local = find_symbol_in_scope(db, scope, name.id.as_str());

        let types: Vec<Option<Type<'db>>> = local
            .iter()
            .flat_map(|definition| self.reference_types_of(*definition))
            .collect();
        (!types.is_empty()).then_some(types)
    }

    /// The types a reference to `definition` can carry: its declared type where it
    /// declares one (`LEVEL: int = 7` reads as `int`), and its assigned type
    /// otherwise (`LEVEL = 7` reads as `Literal[7]`).
    ///
    /// `binding_type` panics on a definition that declares without binding
    /// (`x: int` with no value, outside a stub), hence the category gate.
    fn reference_types_of(&self, definition: Definition<'db>) -> Vec<Option<Type<'db>>> {
        let db = self.db;
        let in_stub = definition.file(db).path(db).extension() == Some("pyi");
        let module = ruff_db::parsed::parsed_module(db, definition.python_file(db)).load(db);
        let category = definition.kind(db).category(in_stub, &module);

        let mut types = Vec::with_capacity(2);
        if category.is_declaration() {
            types.push(
                inferred_declaration(db, definition)
                    .declared()
                    .and_then(|declared| declared.inner_type()),
            );
        }
        if category.is_binding() {
            types.push(Some(binding_type(db, definition)));
        }
        types
    }

    fn qualified_name_of(&self, definition: Definition<'db>) -> Option<String> {
        let db = self.db;
        let mut components = qualified_name_components_from_scope(db, definition.scope(db));
        components.push(self.definition_name_of(definition)?);
        Some(components.join("."))
    }

    /// `Definition::name` covers function, class, type-alias and plain assignment.
    /// A typed module constant (`SEP: str = "/"`) is an annotated assignment, whose
    /// name comes from its target expression.
    fn definition_name_of(&self, definition: Definition<'db>) -> Option<String> {
        let db = self.db;
        definition.name(db).or_else(|| {
            let module = ruff_db::parsed::parsed_module(db, definition.python_file(db)).load(db);
            match definition.kind(db) {
                DefinitionKind::AnnotatedAssignment(assignment) => assignment
                    .target(&module)
                    .as_name_expr()
                    .map(|name| name.id.as_str().to_string()),
                _ => None,
            }
        })
    }

    fn register_type(&mut self, ty: ty_python_semantic::types::Type<'db>) -> TypeId {
        self.registry.register(ty, self.db).type_id
    }

    fn build_call_signature(&mut self, call_expr: &ast::ExprCall) -> Option<CallSignatureInfo> {
        let db = self.db;
        let env = self.env.clone();
        let env = &env;

        // Get the callable type from the function expression
        let func_type = call_expr.func.inferred_type(&self.model)?;
        let callable_type = func_type.try_upcast_to_callable(db, env)?.to_type(db, env);

        // Build typed arguments so check_types can infer TypeVar specializations
        let call_arguments =
            CallArguments::from_arguments_typed(&call_expr.arguments, |splatted_value| {
                splatted_value.inferred_type(&self.model)
            });

        // Bind parameters and run type checking to resolve specializations
        let mut bindings =
            callable_type
                .bindings(db, env)
                .match_parameters(db, env, &call_arguments);
        let constraints = ConstraintSetBuilder::new();
        let _ = bindings.check_types_impl(
            db,
            env,
            &constraints,
            &call_arguments,
            TypeContext::default(),
            &[],
            CheckTypesMode::Finalize,
        );

        // After type checking, `matching_overloads` yields only the overloads that
        // accept these arguments. A call no overload accepts describes the first one.
        let binding = bindings
            .iter_flat()
            .find_map(|callable| callable.matching_overloads().next())
            .map(|(_, binding)| binding)
            .or_else(|| bindings.iter_flat().flatten().next())?;

        let specialization = binding.merged_specialization(db);

        // Compute the specialized return type from the binding
        let return_type_id = Some(self.register_type(binding.return_type()));

        // Extract parameters from the binding's signature
        let (in_concatenate, param_spec_name) = match binding.signature.parameters().kind() {
            ParametersKind::ParamSpec(tv) => (false, Some(tv.name(db).to_string())),
            ParametersKind::Concatenate(ConcatenateTail::ParamSpec(tv)) => {
                (true, Some(tv.name(db).to_string()))
            }
            ParametersKind::Concatenate(ConcatenateTail::Gradual) => (true, None),
            _ => (false, None),
        };

        let parameters: Vec<ParameterInfo> = binding
            .signature
            .parameters()
            .iter()
            .map(|param| {
                let mut ty = param.annotated_type();
                if let Some(spec) = specialization {
                    ty = ty.apply_specialization(db, spec);
                }
                let type_id = Some(self.register_type(ty));

                let (kind, has_default) = match param.kind() {
                    ParameterKind::PositionalOnly { default_type, .. } => {
                        ("positionalOnly", default_type.is_some())
                    }
                    ParameterKind::PositionalOrKeyword { default_type, .. } => {
                        ("positionalOrKeyword", default_type.is_some())
                    }
                    ParameterKind::Variadic { .. } => ("variadic", false),
                    ParameterKind::KeywordOnly { default_type, .. } => {
                        ("keywordOnly", default_type.is_some())
                    }
                    ParameterKind::KeywordVariadic { .. } => ("keywordVariadic", false),
                };

                let default_type_id = param.default_type(db).map(|dt| self.register_type(dt));

                let is_variadic = param.is_variadic() || param.is_keyword_variadic();
                let concatenate_prefix = in_concatenate && !is_variadic;
                let this_param_spec_name = if is_variadic {
                    param_spec_name.clone()
                } else {
                    None
                };

                ParameterInfo {
                    name: param
                        .display_name()
                        .map(|n| n.to_string())
                        .unwrap_or_default(),
                    type_id,
                    kind,
                    has_default,
                    default_type_id,
                    concatenate_prefix,
                    param_spec_name: this_param_spec_name,
                }
            })
            .collect();

        // Extract type arguments from the inferred specialization
        let type_arguments: Vec<TypeId> = specialization
            .map(|spec| {
                spec.types(db)
                    .iter()
                    .map(|&ty| self.register_type(ty))
                    .collect()
            })
            .unwrap_or_default();

        Some(CallSignatureInfo {
            parameters,
            return_type_id,
            type_arguments,
        })
    }

    /// Walks the body of a quoted annotation. The body is absent from the file's own
    /// AST and resolves only against the sub-model ty hands back with it; its ranges are
    /// absolute file offsets, like every other node's.
    ///
    /// ty returns nothing for a string it did not itself read as an annotation.
    /// See README.md: NodeAttribution.
    fn visit_string_annotation_body(&mut self, string: &ast::ExprStringLiteral) {
        let Some((body, sub_model)) = self.model.enter_string_annotation(string) else {
            return;
        };
        let enclosing = std::mem::replace(&mut self.model, sub_model);
        self.visit_expr(body.expr());
        self.model = enclosing;
    }

    fn visit_target(&mut self, target: &ast::Expr) {
        match target {
            ast::Expr::List(ast::ExprList { elts, .. })
            | ast::Expr::Tuple(ast::ExprTuple { elts, .. }) => {
                for element in elts {
                    self.visit_target(element);
                }
            }
            _ => self.visit_expr(target),
        }
    }
}

impl SourceOrderVisitor<'_> for TypeCollector<'_, '_, '_> {
    fn visit_stmt(&mut self, stmt: &ast::Stmt) {
        match stmt {
            ast::Stmt::FunctionDef(function) => {
                if let Some(ty) = function.inferred_type(&self.model) {
                    let type_id = self.register_type(ty);
                    self.record_node("StmtFunctionDef", function.range(), Some(type_id));
                } else {
                    self.record_node("StmtFunctionDef", function.range(), None);
                }
            }
            ast::Stmt::ClassDef(class) => {
                if let Some(ty) = class.inferred_type(&self.model) {
                    let type_id = self.register_type(ty);
                    self.record_node("StmtClassDef", class.range(), Some(type_id));
                } else {
                    self.record_node("StmtClassDef", class.range(), None);
                }
            }
            ast::Stmt::Assign(assign) => {
                self.record_node("StmtAssign", assign.range(), None);
                for target in &assign.targets {
                    self.visit_target(target);
                }
                self.visit_expr(&assign.value);
                return;
            }
            ast::Stmt::For(for_stmt) => {
                self.record_node("StmtFor", for_stmt.range(), None);
                self.visit_target(&for_stmt.target);
                self.visit_expr(&for_stmt.iter);
                self.visit_body(&for_stmt.body);
                self.visit_body(&for_stmt.orelse);
                return;
            }
            ast::Stmt::With(with_stmt) => {
                self.record_node("StmtWith", with_stmt.range(), None);
                for item in &with_stmt.items {
                    if let Some(target) = &item.optional_vars {
                        self.visit_target(target);
                    }
                    self.visit_expr(&item.context_expr);
                }
                self.visit_body(&with_stmt.body);
                return;
            }
            _ => {}
        }

        source_order::walk_stmt(self, stmt);
    }

    fn visit_expr(&mut self, expr: &ast::Expr) {
        let node_kind = expr_kind_name(expr);

        if let Some(ty) = expr.inferred_type(&self.model) {
            let type_id = self.register_type(ty);

            if let ast::Expr::Call(call_expr) = expr {
                let call_sig = self.build_call_signature(call_expr);
                self.record_call_node(expr.range(), Some(type_id), call_sig);
            } else {
                self.record_expr_node(node_kind, expr, Some(ty), Some(type_id));
            }
        } else if let ast::Expr::Call(call_expr) = expr {
            let call_sig = self.build_call_signature(call_expr);
            self.record_call_node(expr.range(), None, call_sig);
        } else {
            self.record_expr_node(node_kind, expr, None, None);
        }

        if let ast::Expr::StringLiteral(string) = expr {
            self.visit_string_annotation_body(string);
        }

        source_order::walk_expr(self, expr);
    }

    fn visit_comprehension(&mut self, comprehension: &ast::Comprehension) {
        self.visit_expr(&comprehension.iter);
        self.visit_target(&comprehension.target);
        for if_expr in &comprehension.ifs {
            self.visit_expr(if_expr);
        }
    }

    fn visit_parameter(&mut self, parameter: &ast::Parameter) {
        let type_id = parameter
            .inferred_type(&self.model)
            .map(|ty| self.register_type(ty));
        let binding = self.parameter_binding(parameter);
        self.record_binding_node("Parameter", parameter.range(), type_id, binding);

        source_order::walk_parameter(self, parameter);
    }

    fn visit_parameter_with_default(&mut self, parameter_with_default: &ast::ParameterWithDefault) {
        let type_id = parameter_with_default
            .inferred_type(&self.model)
            .map(|ty| self.register_type(ty));
        let binding = self.parameter_binding(&parameter_with_default.parameter);
        self.record_binding_node(
            "ParameterWithDefault",
            parameter_with_default.range(),
            type_id,
            binding,
        );

        source_order::walk_parameter_with_default(self, parameter_with_default);
    }

    fn visit_alias(&mut self, alias: &ast::Alias) {
        if let Some(ty) = alias.inferred_type(&self.model) {
            let type_id = self.register_type(ty);
            self.record_node("Alias", alias.range(), Some(type_id));
        } else {
            self.record_node("Alias", alias.range(), None);
        }

        source_order::walk_alias(self, alias);
    }
}

fn module_name_of(
    db: &dyn Db,
    env: &ProgramEnvironment<'_>,
    file: ruff_db::files::File,
) -> Option<String> {
    let resolver_file =
        ty_module_resolver::ResolverFile::new(db, file, env.resolver_environment(db));
    ty_module_resolver::file_to_module(db, resolver_file).map(|m| m.name(db).to_string())
}

/// The scope owning the variable `definition` assigns, and its symbol there.
///
/// PEP 572 binds a walrus target inside a comprehension in the scope containing
/// the comprehension. ty keeps its definition in the comprehension, where its value
/// is inferred, and marks the name there `global` or `nonlocal`. A name the owning
/// scope has no symbol for stays the comprehension's. Where the containing function
/// declares the name `nonlocal` itself, the owner is further out, as for the
/// function's own assignments to it.
fn owning_symbol<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
    symbol: ScopedSymbolId,
) -> (FileScopeId, ScopedSymbolId) {
    let index = semantic_index(db, definition.program_file(db));
    let own = definition.file_scope(db);
    let is_comprehension = |id: FileScopeId| index.scope(id).kind() == ScopeKind::Comprehension;
    if !is_comprehension(own) {
        return (own, symbol);
    }
    let name = index.place_table(own).symbol(symbol).name();
    let (mut scope, mut scoped) = (own, symbol);
    loop {
        let marked = index.place_table(scope).symbol(scoped);
        let owner = if marked.is_global() {
            Some(FileScopeId::global())
        } else if marked.is_nonlocal() {
            index.ancestor_scopes(scope).map(|(id, _)| id).find(|&id| {
                id != scope && !is_comprehension(id) && !index.scope(id).kind().is_class()
            })
        } else {
            None
        };
        let Some((owner, owned)) =
            owner.and_then(|owner| Some((owner, index.place_table(owner).symbol_id(name)?)))
        else {
            return (scope, scoped);
        };
        if owner == scope {
            return (scope, scoped);
        }
        (scope, scoped) = (owner, owned);
    }
}

/// Names the variable from the place table, which covers every kind of
/// definition, where `Definition::name` covers only some.
fn describe_symbol<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    definition: Definition<'db>,
    scope: FileScopeId,
    symbol: ScopedSymbolId,
    unfollowed_import: bool,
) -> SymbolInfo {
    let index = semantic_index(db, definition.program_file(db));
    let name = index.place_table(scope).symbol(symbol).name().to_string();
    let defined_in = (!unfollowed_import)
        .then(|| module_name_of(db, env, definition.file(db)))
        .flatten();
    let qualified_name = defined_in.as_ref().map(|module| {
        let mut components = vec![module.clone()];
        components.extend(symbol_scope_components(db, definition, scope));
        components.push(name.clone());
        components.join(".")
    });
    SymbolInfo {
        name,
        defined_in,
        qualified_name,
    }
}

/// The scopes between the module and a variable `own` owns, outermost first.
/// Class and function scopes read as ty spells them in `qualifiedName`.
/// A type-params scope reads only for its own type params, since it also encloses
/// the generic class's or function's body, whose names ty spells without it.
fn symbol_scope_components<'db>(
    db: &'db dyn Db,
    definition: Definition<'db>,
    own: FileScopeId,
) -> Vec<String> {
    let module = ruff_db::parsed::parsed_module(db, definition.python_file(db)).load(db);
    let index = semantic_index(db, definition.program_file(db));
    let mut components: Vec<String> = index
        .ancestor_scopes(own)
        .filter_map(|(id, scope)| match scope.node() {
            NodeWithScopeKind::Module | NodeWithScopeKind::TypeAlias(_) => None,
            NodeWithScopeKind::Class(class) => Some(class.node(&module).name.to_string()),
            NodeWithScopeKind::Function(function) => Some(format!(
                "<locals of function '{}'>",
                function.node(&module).name
            )),
            NodeWithScopeKind::Lambda(_) => Some("<locals of lambda>".to_string()),
            NodeWithScopeKind::ListComprehension(_) => {
                Some("<locals of list comprehension>".to_string())
            }
            NodeWithScopeKind::SetComprehension(_) => {
                Some("<locals of set comprehension>".to_string())
            }
            NodeWithScopeKind::DictComprehension(_) => {
                Some("<locals of dict comprehension>".to_string())
            }
            NodeWithScopeKind::GeneratorExpression(_) => {
                Some("<locals of generator expression>".to_string())
            }
            _ if id != own => None,
            NodeWithScopeKind::ClassTypeParameters(class) => Some(format!(
                "<type params of class '{}'>",
                class.node(&module).name
            )),
            NodeWithScopeKind::FunctionTypeParameters(function) => Some(format!(
                "<type params of function '{}'>",
                function.node(&module).name
            )),
            NodeWithScopeKind::TypeAliasTypeParameters(alias) => {
                let alias = alias.node(&module);
                let name = alias
                    .name
                    .as_name_expr()
                    .map_or("", |name| name.id.as_str());
                Some(format!("<type params of type alias '{name}'>"))
            }
        })
        .collect();
    components.reverse();
    components
}

fn expr_kind_name(expr: &ast::Expr) -> &'static str {
    match expr {
        ast::Expr::BoolOp(_) => "ExprBoolOp",
        ast::Expr::Named(_) => "ExprNamed",
        ast::Expr::BinOp(_) => "ExprBinOp",
        ast::Expr::UnaryOp(_) => "ExprUnaryOp",
        ast::Expr::Lambda(_) => "ExprLambda",
        ast::Expr::If(_) => "ExprIf",
        ast::Expr::Dict(_) => "ExprDict",
        ast::Expr::Set(_) => "ExprSet",
        ast::Expr::ListComp(_) => "ExprListComp",
        ast::Expr::SetComp(_) => "ExprSetComp",
        ast::Expr::DictComp(_) => "ExprDictComp",
        ast::Expr::Generator(_) => "ExprGenerator",
        ast::Expr::Await(_) => "ExprAwait",
        ast::Expr::Yield(_) => "ExprYield",
        ast::Expr::YieldFrom(_) => "ExprYieldFrom",
        ast::Expr::Compare(_) => "ExprCompare",
        ast::Expr::Call(_) => "ExprCall",
        ast::Expr::FString(_) => "ExprFString",
        ast::Expr::TString(_) => "ExprTString",
        ast::Expr::StringLiteral(_) => "ExprStringLiteral",
        ast::Expr::BytesLiteral(_) => "ExprBytesLiteral",
        ast::Expr::NumberLiteral(_) => "ExprNumberLiteral",
        ast::Expr::BooleanLiteral(_) => "ExprBooleanLiteral",
        ast::Expr::NoneLiteral(_) => "ExprNoneLiteral",
        ast::Expr::EllipsisLiteral(_) => "ExprEllipsisLiteral",
        ast::Expr::Attribute(_) => "ExprAttribute",
        ast::Expr::Subscript(_) => "ExprSubscript",
        ast::Expr::Starred(_) => "ExprStarred",
        ast::Expr::Name(_) => "ExprName",
        ast::Expr::List(_) => "ExprList",
        ast::Expr::Tuple(_) => "ExprTuple",
        ast::Expr::Slice(_) => "ExprSlice",
        ast::Expr::IpyEscapeCommand(_) => "ExprIpyEscapeCommand",
    }
}

#[cfg(test)]
mod tests {
    use std::panic::AssertUnwindSafe;

    use ty_python_semantic::Db;

    use super::catch_collect;

    #[test]
    fn a_panic_becomes_an_error_naming_the_file_and_the_cause() {
        let err = catch_collect("ssl.py", || panic!("assertion `left == right` failed"))
            .expect_err("a panic must be reported, not unwind past the caller");

        assert!(err.contains("ssl.py"), "should name the file: {err}");
        assert!(
            err.contains("assertion `left == right` failed"),
            "should carry ty's panic payload: {err}"
        );
    }

    #[test]
    fn a_salsa_cancellation_keeps_unwinding() {
        let project = tempfile::tempdir().unwrap();
        let (db, _, _) = crate::project::create_database(project.path().to_str().unwrap()).unwrap();
        let db: &dyn Db = &db;
        db.cancellation_token().cancel();

        // Raised by ruff's salsa, which `catch_collect` recognizes only if it is ours too.
        let escaped = std::panic::catch_unwind(AssertUnwindSafe(|| {
            let _: Result<(), _> = catch_collect(
                "x.py",
                AssertUnwindSafe(|| db.unwind_if_revision_cancelled()),
            );
        }))
        .expect_err("a cancellation must propagate past catch_collect");

        assert!(
            matches!(
                escaped.downcast_ref::<salsa::Cancelled>(),
                Some(salsa::Cancelled::Local)
            ),
            "the original cancellation must reach the caller unchanged"
        );
    }
}
