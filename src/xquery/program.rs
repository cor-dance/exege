// src/xquery/program.rs
//
// Compiled programs and running queries
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.
//
//! Links modules into a program, and evaluates its functions and
//! global variables.
//!
//! | Rule | Here |
//! |---|---|
//! | An import makes a module's public names visible, not those the module itself imports | `link` |
//! | A global is evaluated once, on first use. One that needs itself fails with XQDY0054 | [`Instance`] |
//! | A function's body sees its own module's static context and no focus | `Instance::invoke` |

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::rc::{Rc, Weak};
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;

use exi::OwnedName;

use super::check::Checker;
use super::eval::check_type;
use super::parser::error;
use super::prolog::{self, ContextItem, Function, Module, Variable};
use super::{ModuleResolver, ModuleSource};
use crate::xdm::{Atomic, Item, Sequence, XdmFunction, XdmMap};
use crate::xpath::eval::serialize::Output;
use crate::xpath::eval::{eval_expr, function_conversion, single_atomic};
use crate::xpath::{
    DynamicContext, Expr, HostFunctions, SequenceType, StaticContext,
};
use crate::{ErrorCode, Result};

type Key = (Box<str>, Box<str>);

fn key(name: &OwnedName) -> Key {
    let n = name.as_name();
    (n.uri().into(), n.local_name().into())
}

/// A query and the modules it imports, linked.
#[derive(Debug)]
pub(crate) struct Program {
    pub(super) statics: alloc::sync::Arc<StaticContext>,
    pub(super) body: Option<Expr>,
    pub(super) output: Output,
    pub(super) context_items: Vec<ContextItem>,
    functions: BTreeMap<(Key, usize), Rc<Function>>,
    variables: Vec<Variable>,
    variable_index: BTreeMap<Key, usize>,
    /// What the main module itself declares.
    pub(super) own_functions: usize,
    pub(super) own_variables: usize,
}

fn normalize(source: &str) -> String {
    source.replace("\r\n", "\n").replace('\r', "\n")
}

/// Compiles `source` and every module it imports.
pub(super) fn compile(
    source: &str,
    statics: &StaticContext,
    resolver: Option<&dyn ModuleResolver>,
) -> Result<Program> {
    let main = prolog::parse(&normalize(source), statics)?;
    link(main, Vec::new(), statics, resolver)
}

fn parse_library(
    source: &ModuleSource,
    uri: &str,
    statics: &StaticContext,
) -> Result<Module> {
    let mut sc = StaticContext::new();
    sc.set_xpath31_compatibility(statics.is_xpath31());
    sc.set_base_uri(source.location.as_deref().or(statics.base_uri()));
    let module = prolog::parse(&normalize(&source.text), &sc)?;
    if module.uri.as_deref() != Some(uri) {
        return Err(error(
            ErrorCode::Xqst0059,
            "the module has another target namespace",
        ));
    }
    Ok(module)
}

fn link(
    main: Module,
    mut loaded: Vec<ModuleSource>,
    statics: &StaticContext,
    resolver: Option<&dyn ModuleResolver>,
) -> Result<Program> {
    let mut modules = Vec::from([main]);
    let mut next = 0;
    while next < modules.len() {
        let base = modules[next].statics.base_uri().map(Box::<str>::from);
        let own = modules[next].uri.clone();
        let wanted: Vec<_> = modules[next]
            .imports
            .iter()
            .map(|i| (i.uri.clone(), i.hints.clone()))
            .collect();
        for (uri, hints) in wanted {
            let hints: Vec<String> = hints
                .iter()
                .map(|h| {
                    crate::xpath::eval::resolve_ref(h, base.as_deref())
                        .unwrap_or_else(|_| h.as_ref().into())
                })
                .collect();
            let found = match resolver {
                Some(r) => r.modules(&uri, &hints)?,
                None => Vec::new(),
            };
            if found.is_empty() && own.as_deref() != Some(&*uri) {
                return Err(error(
                    ErrorCode::Xqst0059,
                    "cannot find the imported module",
                ));
            }
            for source in found {
                if loaded.contains(&source) {
                    continue;
                }
                modules.push(parse_library(&source, &uri, statics)?);
                loaded.push(source);
            }
        }
        next += 1;
    }

    let mut functions: BTreeMap<(Key, usize), &Function> = BTreeMap::new();
    let mut variables: BTreeMap<Key, &Variable> = BTreeMap::new();
    for m in &modules {
        for f in &m.functions {
            let key = (key(&f.name), f.params.len());
            if functions.insert(key, f).is_some() {
                return Err(error(
                    ErrorCode::Xqst0034,
                    "a function is declared twice",
                ));
            }
        }
        for v in &m.variables {
            if variables.insert(key(&v.name), v).is_some() {
                return Err(error(
                    ErrorCode::Xqst0049,
                    "a variable is declared twice",
                ));
            }
        }
    }
    for m in &modules {
        // A module sees its own names and the public ones it imports.
        let sees = |name: &OwnedName, private: bool, own: bool| {
            own || (!private
                && m.imports
                    .iter()
                    .any(|i| i.uri.as_ref() == name.as_name().uri()))
        };
        let function = |name: &OwnedName, arity: usize| {
            functions.get(&(key(name), arity)).is_some_and(|f| {
                let own = m.functions.iter().any(|g| core::ptr::eq(g, *f));
                sees(name, f.private, own)
            })
        };
        let variable = |name: &OwnedName| {
            m.statics.variables.contains(name)
                || variables.get(&key(name)).is_some_and(|v| {
                    let own = m.variables.iter().any(|w| core::ptr::eq(w, *v));
                    sees(name, v.private, own)
                })
        };
        let mut checker = Checker {
            statics: &m.statics,
            function: &function,
            variable: &variable,
            scope: Vec::new(),
        };
        for f in &m.functions {
            checker.ty(f.ret.as_ref())?;
            for (_, ty) in &f.params {
                checker.ty(ty.as_ref())?;
            }
            checker.scope = f.params.iter().map(|(n, _)| n.clone()).collect();
            if let Some(body) = &f.body {
                checker.expr(body)?;
            }
            checker.scope.clear();
        }
        for v in &m.variables {
            checker.ty(v.ty.as_ref())?;
            // A function may use the variable, but not its own value.
            let variable =
                |name: &OwnedName| name != &v.name && variable(name);
            let mut checker = Checker {
                statics: &m.statics,
                function: &function,
                variable: &variable,
                scope: Vec::new(),
            };
            if let Some(value) = &v.value {
                checker.expr(value)?;
            }
        }
        if let Some(c) = &m.context_item {
            checker.ty(c.ty.as_ref())?;
            if let Some(value) = &c.value {
                checker.expr(value)?;
            }
        }
        if let Some(body) = &m.body {
            checker.expr(body)?;
        }
    }

    let own_functions = modules[0].functions.len();
    let own_variables = modules[0].variables.len();
    let statics = modules[0].statics.clone();
    let body = modules[0].body.take();
    let output = core::mem::take(&mut modules[0].output);
    let mut program = Program {
        statics,
        body,
        output,
        context_items: Vec::new(),
        functions: BTreeMap::new(),
        variables: Vec::new(),
        variable_index: BTreeMap::new(),
        own_functions,
        own_variables,
    };
    for m in modules {
        program.context_items.extend(m.context_item);
        for f in m.functions {
            let key = (key(&f.name), f.params.len());
            program.functions.insert(key, Rc::new(f));
        }
        for v in m.variables {
            program
                .variable_index
                .insert(key(&v.name), program.variables.len());
            program.variables.push(v);
        }
    }
    Ok(program)
}

impl Program {
    pub(super) fn external_names(&self) -> impl Iterator<Item = &OwnedName> {
        let declared = self.variables.iter().filter(|v| v.external);
        declared.map(|v| &v.name).chain(self.statics.variables.iter())
    }
}

enum Global {
    Pending,
    Running,
    Ready(Sequence),
}

/// One evaluation of a program.
pub(crate) struct Instance {
    program: Rc<Program>,
    globals: RefCell<Vec<Global>>,
    external: Vec<(OwnedName, Sequence)>,
    context: RefCell<Global>,
    /// Whether the code may read what its caller may.
    trusted: bool,
    me: Weak<Instance>,
}

/// The modules an untrusted module can import: none.
struct Untrusted;

impl ModuleResolver for Untrusted {
    fn modules(&self, uri: &str, _: &[String]) -> Result<Vec<ModuleSource>> {
        Err(crate::xpath::eval::untrusted(uri))
    }
}

impl Instance {
    /// Starts an evaluation in `ctx`, whose variables supply the
    /// external ones in `external`.
    pub(super) fn new(
        program: Rc<Program>,
        external: Vec<(OwnedName, Sequence)>,
    ) -> Rc<Self> {
        Self::with_trust(program, external, true)
    }

    fn with_trust(
        program: Rc<Program>,
        external: Vec<(OwnedName, Sequence)>,
        trusted: bool,
    ) -> Rc<Self> {
        Rc::new_cyclic(|me| Instance {
            trusted,
            globals: RefCell::new(
                program.variables.iter().map(|_| Global::Pending).collect(),
            ),
            context: RefCell::new(Global::Pending),
            program,
            external,
            me: me.clone(),
        })
    }

    /// Evaluates the query's body.
    pub(super) fn run<'g>(
        &self,
        ctx: &DynamicContext<'_, 'g>,
    ) -> Result<Sequence> {
        let ctx = self.focus(ctx)?;
        // Variable initializers are evaluated before the query body.
        for (i, _) in self.program.variables.iter().enumerate() {
            self.global(i, &ctx)?;
        }
        match &self.program.body {
            Some(body) => eval_expr(body, &ctx, Some(self)),
            None => Ok(Sequence::empty()),
        }
    }

    /// `ctx` with this program's static context and the context item it
    /// declares.
    fn focus<'d, 'g>(
        &self,
        ctx: &DynamicContext<'d, 'g>,
    ) -> Result<DynamicContext<'d, 'g>> {
        let mut out = ctx.clone().with_static_rc(&self.program.statics);
        out.clear_vars();
        if !self.trusted {
            out = out.sandbox();
        }
        let supplied = ctx.context_item().cloned();
        let value = self.program.context_items.iter().find(|c| {
            c.value.is_some() && (!c.external || supplied.is_none())
        });
        *self.context.borrow_mut() = Global::Running;
        let item = match value.and_then(|c| Some((c, c.value.as_ref()?))) {
            Some((c, expr)) => {
                let inner = out.without_focus().with_static_rc(&c.statics);
                let v = eval_expr(expr, &inner, Some(self))?;
                if v.len() != 1 {
                    return Err(error(
                        ErrorCode::Xpty0004,
                        "the context item is one item",
                    ));
                }
                v.first().cloned()
            }
            None => supplied,
        };
        for c in &self.program.context_items {
            match &item {
                Some(item) => {
                    let v = Sequence::one(item.clone());
                    if let Some(ty) = &c.ty {
                        check_type(&v, ty, &out)?;
                    }
                }
                None if c.external => {
                    return Err(error(
                        ErrorCode::Xpdy0002,
                        "the query needs a context item",
                    ));
                }
                None => {}
            }
        }
        *self.context.borrow_mut() =
            Global::Ready(item.iter().cloned().collect());
        Ok(match item {
            Some(item) => out.with_context_item(item),
            None => out.without_focus(),
        })
    }

    fn global(
        &self,
        index: usize,
        ctx: &DynamicContext<'_, '_>,
    ) -> Result<Sequence> {
        match &self.globals.borrow()[index] {
            Global::Ready(v) => return Ok(v.clone()),
            Global::Running => {
                return Err(error(
                    ErrorCode::Xqdy0054,
                    "a variable depends on itself",
                ));
            }
            Global::Pending => {}
        }
        let var = &self.program.variables[index];
        self.globals.borrow_mut()[index] = Global::Running;
        let result = self.initial(var, ctx);
        self.globals.borrow_mut()[index] = match &result {
            Ok(v) => Global::Ready(v.clone()),
            Err(_) => Global::Pending,
        };
        result
    }

    fn initial(
        &self,
        var: &Variable,
        ctx: &DynamicContext<'_, '_>,
    ) -> Result<Sequence> {
        let mut inner = ctx.without_focus().with_static_rc(&var.statics);
        inner.clear_vars();
        if let Global::Ready(item) = &*self.context.borrow() {
            if let Some(item) = item.first() {
                inner = inner.with_context_item(item.clone());
            }
        }
        let supplied = var
            .external
            .then(|| {
                self.external
                    .iter()
                    .rev()
                    .find(|(n, _)| n.as_name() == var.name.as_name())
            })
            .flatten();
        let value = match (supplied, &var.value) {
            (Some((_, v)), _) => v.clone(),
            (None, Some(expr)) => eval_expr(expr, &inner, Some(self))?,
            (None, None) => {
                return Err(error(
                    ErrorCode::Xpdy0002,
                    "an external variable has no value",
                ));
            }
        };
        match &var.ty {
            Some(ty) => check_type(&value, ty, &inner),
            None => Ok(value),
        }
    }

    fn invoke(
        &self,
        f: &Function,
        args: &[Sequence],
        ctx: &DynamicContext<'_, '_>,
    ) -> Result<Sequence> {
        let Some(body) = &f.body else {
            return Err(error(
                ErrorCode::Xpdy0130,
                "external functions are not supported",
            ));
        };
        let mut inner = ctx.without_focus().with_static_rc(&f.statics);
        inner.clear_vars();
        if !self.trusted {
            inner = inner.sandbox();
        }
        for ((name, ty), arg) in f.params.iter().zip(args) {
            let value = function_conversion(arg, ty.as_ref(), &inner)?;
            inner.bind_var(name.clone(), value);
        }
        let result = eval_expr(body, &inner, Some(self))?;
        function_conversion(&result, f.ret.as_ref(), &inner)
    }

    fn item(&self, f: &Rc<Function>) -> Item {
        let declared = DeclaredFunction {
            instance: self.me.upgrade().expect("a running query"),
            function: f.clone(),
        };
        Item::Function(XdmFunction::new(
            Some(f.name.clone()),
            f.params.len(),
            declared,
        ))
    }
}

impl<'g> HostFunctions<'g> for Instance {
    fn call(
        &self,
        name: &OwnedName,
        args: &[Sequence],
        ctx: &DynamicContext<'_, 'g>,
    ) -> Option<Result<Sequence>> {
        let f = self.program.functions.get(&(key(name), args.len()))?;
        Some(ctx.enter_call().and_then(|ctx| self.invoke(f, args, &ctx)))
    }

    fn variable(
        &self,
        name: &OwnedName,
        ctx: &DynamicContext<'_, 'g>,
    ) -> Option<Result<Sequence>> {
        match self.program.variable_index.get(&key(name)) {
            Some(&index) => Some(self.global(index, ctx)),
            None => {
                let found = self
                    .external
                    .iter()
                    .find(|(n, _)| n.as_name() == name.as_name())?;
                Some(Ok(found.1.clone()))
            }
        }
    }

    fn function(&self, name: &OwnedName, arity: usize) -> Option<Item> {
        let f = self.program.functions.get(&(key(name), arity))?;
        Some(self.item(f))
    }
}

/// The payload of a function item for a declared function.
pub(crate) struct DeclaredFunction {
    instance: Rc<Instance>,
    function: Rc<Function>,
}

impl DeclaredFunction {
    pub(crate) fn call(
        &self,
        args: &[Sequence],
        ctx: &DynamicContext<'_, '_>,
    ) -> Result<Sequence> {
        if args.len() != self.function.params.len() {
            return Err(error(
                ErrorCode::Xpty0004,
                "wrong number of arguments",
            ));
        }
        self.instance.invoke(&self.function, args, ctx)
    }

    pub(crate) fn signature(
        &self,
    ) -> (&prolog::Params, Option<&SequenceType>) {
        (&self.function.params, self.function.ret.as_ref())
    }
}

/// `fn:load-xquery-module` (F&O 4.0 §14.4.2).
pub(crate) fn load_module(
    args: &[Sequence],
    ctx: &DynamicContext<'_, '_>,
) -> Result<Sequence> {
    let uri = single_atomic(&args[0], ctx)?.to_xpath_string();
    if uri.is_empty() {
        return Err(error(ErrorCode::Foqm0001, "the module URI is empty"));
    }
    let options = args
        .get(1)
        .and_then(Sequence::first)
        .and_then(Item::as_map)
        .cloned()
        .unwrap_or_default();
    let xpath31 = ctx.static_context().is_xpath31();
    if !xpath31 {
        crate::xpath::eval::library::checked_options(
            &options,
            &[
                ("xquery-version", "xs:decimal?"),
                ("location-hints", "xs:string*"),
                ("context-item", "item()?"),
                ("context-value", "item()*"),
                ("variables", "map(xs:QName, item()*)?"),
                ("vendor-options", "map(xs:QName, item()*)?"),
                ("content", "xs:string?"),
                ("trusted", "xs:boolean?"),
            ],
            ctx,
        )?;
    }
    let option = |name: &str| options.get(&Atomic::string(name));
    for name in ["variables", "vendor-options"] {
        let named = |k: &Atomic| matches!(k, Atomic::QName(_));
        let valid = option(name).is_none_or(|v| {
            v.len() == 1
                && v.first()
                    .and_then(Item::as_map)
                    .is_some_and(|m| m.entries().iter().all(|(k, _)| named(k)))
        });
        if !valid {
            return Err(error(
                ErrorCode::Xpty0004,
                "expected a map with QName keys",
            ));
        }
    }
    let strings = option("location-hints").is_none_or(|v| {
        v.iter().all(|i| matches!(i, Item::Atomic(Atomic::String(_))))
    });
    if !strings || option("context-item").is_some_and(|v| v.len() > 1) {
        return Err(error(ErrorCode::Xpty0004, "invalid option value"));
    }
    if let Some(v) = option("xquery-version").filter(|v| !v.is_empty()) {
        let atom = single_atomic(v, ctx)?;
        if !matches!(atom, Atomic::Decimal(_) | Atomic::Integer(_)) {
            return Err(error(
                ErrorCode::Xpty0004,
                "xquery-version must be xs:decimal",
            ));
        }
        let v = atom.to_f64()?;
        if ![1.0, 3.0, 3.1, 4.0].contains(&v) {
            return Err(error(
                ErrorCode::Foqm0006,
                "unsupported XQuery version",
            ));
        }
    }
    let mut hints = Vec::new();
    for hint in option("location-hints").into_iter().flat_map(|v| v.iter()) {
        let hint = ctx.item_string(hint)?;
        let base = ctx.static_context().base_uri();
        hints.push(
            crate::xpath::eval::resolve_ref(&hint, base).unwrap_or(hint),
        );
    }
    let resolver = ctx.module_resolver();
    let trusted = ctx.trusts(&options)?;
    // XPath 4.0: the text of the module itself.
    let content = option("content").filter(|v| !v.is_empty());
    let found = match (&resolver, content) {
        (_, Some(text)) if !ctx.static_context().is_xpath31() => {
            Vec::from([ModuleSource {
                location: ctx.static_context().base_uri().map(Into::into),
                text: single_atomic(text, ctx)?.to_xpath_string().into(),
            }])
        }
        (Some(r), _) => r.modules(&uri, &hints)?,
        _ => Vec::new(),
    };
    let Some(source) = found.first() else {
        return Err(error(ErrorCode::Foqm0002, "cannot find the module"));
    };
    let bad = |e: crate::Error| {
        if e.code() == ErrorCode::Fodc0016 {
            return e;
        }
        crate::Error::new(
            ErrorCode::Foqm0003,
            alloc::format!("the module has a static error: {e}"),
        )
    };
    let statics = ctx.static_context();
    let module = parse_library(source, &uri, statics).map_err(bad)?;
    let program = link(
        module,
        Vec::from([source.clone()]),
        statics,
        match trusted {
            true => resolver.as_deref().map(|r| r as _),
            false => Some(&Untrusted),
        },
    )
    .map_err(bad)?;

    let mut external = Vec::new();
    if let Some(vars) =
        option("variables").and_then(Sequence::first).and_then(Item::as_map)
    {
        for (name, value) in vars.entries() {
            let Atomic::QName(name) = name else {
                return Err(error(
                    ErrorCode::Xpty0004,
                    "a variable is named by a QName",
                ));
            };
            external.push((name.clone(), value.clone()));
        }
    }
    let program = Rc::new(program);
    let instance = Instance::with_trust(program.clone(), external, trusted);
    let start = match option("context-item").and_then(Sequence::first) {
        Some(item) => ctx.clone().with_context_item(item.clone()),
        None => ctx.without_focus(),
    };
    let typed = |e: crate::Error| match e.code() {
        ErrorCode::Xpty0004 => {
            error(ErrorCode::Foqm0005, "a value has the wrong type")
        }
        _ => e,
    };
    let inner = instance.focus(&start).map_err(typed)?;
    let mut variables = XdmMap::new();
    for (i, v) in program.variables[..program.own_variables]
        .iter()
        .enumerate()
        .filter(|(_, v)| !v.private)
    {
        let value = instance.global(i, &inner).map_err(typed)?;
        variables.insert(Atomic::QName(v.name.clone()), value);
    }
    let mut functions = XdmMap::new();
    for f in program.functions.values() {
        if f.private || f.name.as_name().uri() != uri {
            continue;
        }
        let name = Atomic::QName(f.name.clone());
        let mut arities = functions
            .get(&name)
            .and_then(Sequence::first)
            .and_then(Item::as_map)
            .cloned()
            .unwrap_or_default();
        arities.insert(
            Atomic::integer(f.params.len() as i64),
            Sequence::one(instance.item(f)),
        );
        functions.insert(name, Sequence::one(Item::from(arities)));
    }
    let mut out = XdmMap::new();
    for (name, map) in [("variables", variables), ("functions", functions)] {
        out.insert(Atomic::string(name), Sequence::one(Item::from(map)));
    }
    if !xpath31 {
        let label = OwnedName::new(
            crate::xpath::eval::FN_NS,
            "load-xquery-module-record",
        );
        out = out.with_label(label);
    }
    Ok(Sequence::one(Item::from(out)))
}
