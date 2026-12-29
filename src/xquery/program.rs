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
//! | A function's body sees its own module's static context and no focus | `Invocation` |

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::rc::{Rc, Weak};
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::sync::atomic::{AtomicU64, Ordering};

use exi::OwnedName;

use super::check::Checker;
use super::eval::check_type;
use super::parser::error;
use super::prolog::{
    self, ContextItem, Ctor, Function, Module, Param, RecordFieldDecl,
    Variable,
};
use super::{ModuleResolver, ModuleSource};
use crate::xdm::{Atomic, Item, Sequence, XdmFunction, XdmMap};
use crate::xpath::ast::RecordField;
use crate::xpath::eval::run::Cx;
use crate::xpath::eval::serialize::Output;
use crate::xpath::eval::work::{Stage, Work};
use crate::xpath::eval::{
    BareFunctions, NamedType, cast_to_item_type, eval_expr, eval_invocation,
    function_conversion, relabel_record, single_atomic,
};
use crate::xpath::{
    DynamicContext, Expr, HostFunctions, ItemType, QNameRef, SequenceType,
    StaticContext,
};
use crate::{ErrorCode, Result};

static NEXT_RECORD_ID: AtomicU64 = AtomicU64::new(1);

fn braced_qname(name: &OwnedName) -> QNameRef {
    QNameRef::Braced {
        uri: name.as_name().uri().into(),
        local: name.as_name().local_name().into(),
    }
}

fn is_atomic_ctor_type(item: &ItemType) -> bool {
    match item {
        ItemType::Atomic(_) | ItemType::Enum(_) => true,
        ItemType::Choice(types) => types.iter().all(is_atomic_ctor_type),
        _ => false,
    }
}

fn is_record_ref(name: &Key, visible_records: &[Key]) -> bool {
    visible_records.contains(name)
}

enum VisibleEntry<'a> {
    Type(&'a prolog::TypeDecl),
    Record(&'a prolog::RecordDecl, u64),
}

fn resolve_alias_item(
    ty: &ItemType,
    sc: &StaticContext,
    visible: &BTreeMap<Key, VisibleEntry<'_>>,
    record_keys: &[Key],
    visiting: &mut Vec<Key>,
) -> Result<ItemType> {
    Ok(match ty {
        ItemType::Atomic(q) => {
            let name = sc.resolve_element_name(q)?;
            let k = key(&name);
            if is_record_ref(&k, record_keys) {
                return Ok(ItemType::Atomic(braced_qname(&name)));
            }
            if let Some(VisibleEntry::Type(td)) = visible.get(&k) {
                if visiting.contains(&k) {
                    return Err(error(
                        ErrorCode::Xqst0140,
                        "a type refers to itself",
                    ));
                }
                visiting.push(k);
                let expanded = resolve_alias_item(
                    &td.ty,
                    &td.statics,
                    visible,
                    record_keys,
                    visiting,
                )?;
                visiting.pop();
                return Ok(expanded);
            }
            ItemType::Atomic(braced_qname(&name))
        }
        ItemType::Map { key, value } => ItemType::Map {
            key: Box::new(resolve_alias_item(
                key,
                sc,
                visible,
                record_keys,
                visiting,
            )?),
            value: Box::new(resolve_alias_seq(
                value,
                sc,
                visible,
                record_keys,
                visiting,
            )?),
        },
        ItemType::Array(member) => ItemType::Array(Box::new(
            resolve_alias_seq(member, sc, visible, record_keys, visiting)?,
        )),
        ItemType::Choice(types) => ItemType::Choice(
            types
                .iter()
                .map(|t| {
                    resolve_alias_item(t, sc, visible, record_keys, visiting)
                })
                .collect::<Result<_>>()?,
        ),
        ItemType::Record { fields, extensible } => ItemType::Record {
            fields: fields
                .iter()
                .map(|f| {
                    let mut f = f.clone();
                    f.ty = resolve_alias_seq(
                        &f.ty,
                        sc,
                        visible,
                        record_keys,
                        visiting,
                    )?;
                    Ok(f)
                })
                .collect::<Result<_>>()?,
            extensible: *extensible,
        },
        ItemType::Function { params, ret } => ItemType::Function {
            params: params
                .iter()
                .map(|t| {
                    resolve_alias_seq(t, sc, visible, record_keys, visiting)
                })
                .collect::<Result<_>>()?,
            ret: Box::new(resolve_alias_seq(
                ret,
                sc,
                visible,
                record_keys,
                visiting,
            )?),
        },
        ItemType::Node(crate::xpath::NodeTest::Element(Some(
            crate::xpath::NameTest::Name(q),
        ))) => {
            let name = sc.resolve_element_name(q)?;
            ItemType::Node(crate::xpath::NodeTest::Element(Some(
                crate::xpath::NameTest::Name(braced_qname(&name)),
            )))
        }
        other => other.clone(),
    })
}

fn resolve_alias_seq(
    ty: &SequenceType,
    sc: &StaticContext,
    visible: &BTreeMap<Key, VisibleEntry<'_>>,
    record_keys: &[Key],
    visiting: &mut Vec<Key>,
) -> Result<SequenceType> {
    Ok(match ty {
        SequenceType::Items { item, occurrence } => SequenceType::Items {
            item: resolve_alias_item(
                item,
                sc,
                visible,
                record_keys,
                visiting,
            )?,
            occurrence: *occurrence,
        },
        SequenceType::Empty => SequenceType::Empty,
    })
}

fn collect_record_chain(
    rec_key: &Key,
    all_records: &BTreeMap<Key, (&prolog::RecordDecl, u64)>,
    visiting: &mut Vec<Key>,
) -> Result<(Vec<OwnedName>, Vec<RecordFieldDecl>, Vec<Expr>)> {
    if visiting.contains(rec_key) {
        return Err(error(
            ErrorCode::Xqst0155,
            "a record type extends itself",
        ));
    }
    let Some((rec, _)) = all_records.get(rec_key) else {
        return Err(error(ErrorCode::Xqst0155, "unknown base record type"));
    };
    let mut parents = Vec::new();
    let mut merged: Vec<RecordFieldDecl> = Vec::new();
    let mut checks = Vec::new();
    if let Some(base) = &rec.base {
        let bk = key(base);
        visiting.push(rec_key.clone());
        let (bp, bf, bc) = collect_record_chain(&bk, all_records, visiting)?;
        visiting.pop();
        parents.push(base.clone());
        parents.extend(bp);
        merged.extend(bf);
        checks.extend(bc);
    }
    for f in &rec.fields {
        if let Some(existing) = merged.iter_mut().find(|m| m.name == f.name) {
            if !existing.fixed || !f.fixed {
                return Err(error(
                    ErrorCode::Xpst0021,
                    "duplicate record field name",
                ));
            }
            let mut overridden = f.clone();
            let is_default_any = matches!(
                f.ty,
                SequenceType::Items {
                    item: crate::xpath::ItemType::AnyItem,
                    occurrence: crate::xpath::Occurrence::ZeroOrMore,
                }
            );
            if is_default_any {
                overridden.ty = existing.ty.clone();
            } else if !crate::xpath::eval::subtype_seq(&f.ty, &existing.ty) {
                return Err(error(
                    ErrorCode::Xqst0155,
                    "incompatible %fixed field override",
                ));
            }
            *existing = overridden;
        } else {
            merged.push(f.clone());
        }
    }
    checks.extend(rec.checks.iter().cloned());
    Ok((parents, merged, checks))
}

fn insert_type<'a>(
    visible: &mut BTreeMap<Key, VisibleEntry<'a>>,
    record_keys: &mut Vec<Key>,
    k: Key,
    entry: VisibleEntry<'a>,
) -> Result<()> {
    if matches!(entry, VisibleEntry::Record(..)) {
        record_keys.push(k.clone());
    }
    if visible.insert(k, entry).is_some() {
        return Err(error(
            ErrorCode::Xqst0146,
            "a type or record is declared twice",
        ));
    }
    Ok(())
}

type RecordCheck = (usize, Vec<RecordFieldDecl>, Vec<Expr>);

fn link_types_and_ctors(modules: &mut [Module]) -> Result<Vec<RecordCheck>> {
    // Assign unique nominal IDs to every declared record across
    // modules.
    let mut record_ids: Vec<Vec<u64>> = Vec::with_capacity(modules.len());
    let mut all_records: BTreeMap<Key, (&prolog::RecordDecl, u64)> =
        BTreeMap::new();
    for m in modules.iter() {
        let ids: Vec<u64> = m
            .records
            .iter()
            .map(|r| {
                let id = NEXT_RECORD_ID.fetch_add(1, Ordering::Relaxed);
                all_records.entry(key(&r.name)).or_insert((r, id));
                id
            })
            .collect();
        record_ids.push(ids);
    }

    let mut module_types: Vec<Arc<Vec<NamedType>>> =
        Vec::with_capacity(modules.len());
    let mut module_ctors: Vec<Vec<Function>> =
        Vec::with_capacity(modules.len());
    let mut record_checks: Vec<(usize, Vec<RecordFieldDecl>, Vec<Expr>)> =
        Vec::new();

    for (mi, m) in modules.iter().enumerate() {
        let mut visible: BTreeMap<Key, VisibleEntry<'_>> = BTreeMap::new();
        let mut record_keys: Vec<Key> = Vec::new();
        for td in &m.types {
            insert_type(
                &mut visible,
                &mut record_keys,
                key(&td.name),
                VisibleEntry::Type(td),
            )?;
        }
        for (ri, rd) in m.records.iter().enumerate() {
            insert_type(
                &mut visible,
                &mut record_keys,
                key(&rd.name),
                VisibleEntry::Record(rd, record_ids[mi][ri]),
            )?;
        }
        for (oi, other) in modules.iter().enumerate() {
            if oi == mi {
                continue;
            }
            for td in other.types.iter().filter(|t| !t.private) {
                let imported = m
                    .imports
                    .iter()
                    .any(|i| i.uri.as_ref() == td.name.as_name().uri());
                if imported {
                    insert_type(
                        &mut visible,
                        &mut record_keys,
                        key(&td.name),
                        VisibleEntry::Type(td),
                    )?;
                }
            }
            for (ri, rd) in other.records.iter().enumerate() {
                if rd.private {
                    continue;
                }
                let imported = m
                    .imports
                    .iter()
                    .any(|i| i.uri.as_ref() == rd.name.as_name().uri());
                if imported {
                    insert_type(
                        &mut visible,
                        &mut record_keys,
                        key(&rd.name),
                        VisibleEntry::Record(rd, record_ids[oi][ri]),
                    )?;
                }
            }
        }

        let mut named_types = Vec::new();
        let mut ctors = Vec::new();
        for (k, entry) in &visible {
            match entry {
                VisibleEntry::Type(td) => {
                    let mut visiting = alloc::vec![k.clone()];
                    let ty = resolve_alias_item(
                        &td.ty,
                        &td.statics,
                        &visible,
                        &record_keys,
                        &mut visiting,
                    )?;
                    named_types.push(NamedType {
                        name: td.name.clone(),
                        ty,
                        fields: Vec::new(),
                        checks: Vec::new(),
                        scope: Some(td.statics.clone()),
                        labeled: false,
                        id: 0,
                        parents: Vec::new(),
                    });
                }
                VisibleEntry::Record(rd, id) => {
                    let mut visiting = Vec::new();
                    let (parents, merged, checks) =
                        collect_record_chain(k, &all_records, &mut visiting)?;
                    let mut fields = Vec::with_capacity(merged.len());
                    let mut inits = Vec::new();
                    for f in &merged {
                        let mut v = Vec::new();
                        let expanded_ty = resolve_alias_seq(
                            &f.ty,
                            &rd.statics,
                            &visible,
                            &record_keys,
                            &mut v,
                        )?;
                        fields.push(RecordField {
                            name: f.name.clone(),
                            ty: expanded_ty,
                            optional: false,
                        });
                        if let Some(def) = &f.default {
                            inits.push((f.name.clone(), def.clone(), f.fixed));
                        }
                    }
                    named_types.push(NamedType {
                        name: rd.name.clone(),
                        ty: ItemType::Record { fields, extensible: false },
                        fields: inits,
                        checks,
                        scope: Some(rd.statics.clone()),
                        labeled: true,
                        id: *id,
                        parents,
                    });
                }
            }
        }

        let item_types = Arc::new(named_types);
        for td in &m.types {
            let Some(nt) = item_types
                .iter()
                .find(|t| t.name.as_name() == td.name.as_name())
            else {
                continue;
            };
            if is_atomic_ctor_type(&nt.ty) {
                let mut sc = td.statics.as_ref().clone();
                sc.set_item_types(item_types.clone());
                ctors.push(Function {
                    name: td.name.clone(),
                    params: alloc::vec![Param {
                        name: OwnedName::new("", "value"),
                        ty: None,
                        default: Some(Expr::ContextItem),
                    }],
                    ret: None,
                    body: Some(Expr::Sequence(Vec::new())),
                    ctor: Some(Ctor::Type(nt.ty.clone())),
                    annotations: Vec::new(),
                    private: td.private,
                    statics: Arc::new(sc),
                });
            }
        }
        for rd in &m.records {
            let mut visiting = Vec::new();
            let (_, merged, checks) = collect_record_chain(
                &key(&rd.name),
                &all_records,
                &mut visiting,
            )?;
            record_checks.push((mi, merged.clone(), checks));
            let params: Vec<Param> = merged
                .into_iter()
                .filter(|f| !f.fixed)
                .map(|f| Param {
                    name: OwnedName::new("", &f.name),
                    ty: Some(f.ty),
                    default: f.default,
                })
                .collect();
            let mut sc = rd.statics.as_ref().clone();
            sc.set_item_types(item_types.clone());
            ctors.push(Function {
                name: rd.name.clone(),
                params,
                ret: Some(crate::xpath::SequenceType::Items {
                    item: crate::xpath::ItemType::Atomic(braced_qname(
                        &rd.name,
                    )),
                    occurrence: crate::xpath::Occurrence::One,
                }),
                body: Some(Expr::Sequence(Vec::new())),
                ctor: Some(Ctor::Record(rd.name.clone())),
                annotations: Vec::new(),
                private: rd.private,
                statics: Arc::new(sc),
            });
        }
        module_types.push(item_types);
        module_ctors.push(ctors);
    }

    for (mi, m) in modules.iter_mut().enumerate() {
        m.functions.extend(module_ctors.remove(0));
        let types = module_types[mi].clone();
        let mut bare: BareFunctions = Vec::new();
        for f in &m.functions {
            if f.name.as_name().uri().is_empty() {
                bare.push((
                    f.name.as_name().local_name().into(),
                    f.min_arity()..=f.max_arity(),
                ));
            }
        }
        let bare = Arc::new(bare);
        let apply = |sc: &mut Arc<StaticContext>| {
            let mut copy = sc.as_ref().clone();
            copy.set_item_types(types.clone());
            copy.set_bare_functions(bare.clone());
            *sc = Arc::new(copy);
        };
        apply(&mut m.statics);
        for f in &mut m.functions {
            apply(&mut f.statics);
        }
        for v in &mut m.variables {
            apply(&mut v.statics);
        }
        if let Some(c) = &mut m.context_item {
            apply(&mut c.statics);
        }
    }
    Ok(record_checks)
}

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

/// Collects and compiles schemas imported by any module in `modules`
/// and attaches the resulting [`exi::grammar::GrammarSet`] to every
/// module's static contexts.
#[cfg(feature = "xml")]
fn link_schemas(
    modules: &mut [Module],
    statics: &StaticContext,
    resolver: Option<&dyn ModuleResolver>,
) -> Result<()> {
    const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";
    const BUILTIN_XML_XSD: &[u8] = br#"<xs:schema xmlns:xs="http://www.w3.org/2001/XMLSchema" targetNamespace="http://www.w3.org/XML/1998/namespace">
  <xs:attribute name="lang" type="xs:string"/>
  <xs:attribute name="space" type="xs:NCName"/>
  <xs:attribute name="base" type="xs:anyURI"/>
  <xs:attribute name="id" type="xs:ID"/>
</xs:schema>"#;

    if !modules.iter().any(|m| !m.schemas.is_empty()) {
        return Ok(());
    }
    let mut docs: Vec<(String, Vec<u8>)> = Vec::new();
    for m in modules.iter() {
        let base = m.statics.base_uri();
        for imp in &m.schemas {
            let hints: Vec<String> = imp
                .hints
                .iter()
                .map(|h| {
                    crate::xpath::eval::resolve_ref(h, base)
                        .unwrap_or_else(|_| h.as_ref().into())
                })
                .collect();
            let found = match resolver {
                Some(r) => r.schemas(&imp.uri, &hints)?,
                None => Vec::new(),
            };
            if found.is_empty() && statics.schema().is_none() {
                return Err(error(
                    ErrorCode::Xqst0059,
                    "cannot find the imported schema",
                ));
            }
            for (loc, bytes) in found {
                if !docs.iter().any(|(u, _)| u == &loc) {
                    docs.push((loc, bytes));
                }
            }
        }
    }
    let schema = if docs.is_empty() {
        statics.schema().cloned().ok_or_else(|| {
            error(ErrorCode::Xqst0059, "cannot find the imported schema")
        })?
    } else {
        let mut compiler = exi::xsd::XsdCompiler::new();
        let mut has_xml = false;
        let mut roots: Vec<&str> = Vec::new();
        let strings = exi::strings::GlobalStrings::new(
            exi::strings::GlobalConfig::new(),
        )
        .map_err(|e| {
            crate::Error::new(
                ErrorCode::Xqst0059,
                alloc::string::ToString::to_string(&e),
            )
        })?;
        for (loc, bytes) in &docs {
            if let Ok(doc) = exi::dom::Document::parse_xml(&strings, bytes) {
                if doc
                    .root()
                    .and_then(|r| doc.attribute(r, "targetNamespace"))
                    .as_deref()
                    == Some(XML_NS)
                {
                    has_xml = true;
                }
            }
            compiler = compiler.document(loc.as_str(), bytes);
            roots.push(loc.as_str());
        }
        if !has_xml {
            compiler = compiler.document("__builtin_xml.xsd", BUILTIN_XML_XSD);
            roots.push("__builtin_xml.xsd");
        }
        let set = compiler.compile_documents(roots).map_err(|e| {
            crate::Error::new(
                ErrorCode::Xqst0059,
                alloc::string::ToString::to_string(&e),
            )
        })?;
        Arc::new(set)
    };
    let apply = |sc: &mut Arc<StaticContext>| {
        let mut copy = sc.as_ref().clone();
        copy = copy.with_schema(schema.clone());
        *sc = Arc::new(copy);
    };
    for m in modules.iter_mut() {
        apply(&mut m.statics);
        for f in &mut m.functions {
            apply(&mut f.statics);
        }
        for v in &mut m.variables {
            apply(&mut v.statics);
        }
        if let Some(c) = &mut m.context_item {
            apply(&mut c.statics);
        }
    }
    Ok(())
}

/// Turns the line ends of XML 1.0 or 1.1 into LF (XQuery 4.0 §A.3.3).
fn normalize(source: &str, statics: &StaticContext) -> String {
    let text = source.replace("\r\n", "\n");
    if statics.is_xml11() {
        text.replace("\r\u{85}", "\n")
            .replace(['\r', '\u{85}', '\u{2028}'], "\n")
    } else {
        text.replace('\r', "\n")
    }
}

/// Compiles `source` and every module it imports.
pub(super) fn compile(
    source: &str,
    statics: &StaticContext,
    resolver: Option<&dyn ModuleResolver>,
) -> Result<Program> {
    let main = prolog::parse(&normalize(source, statics), statics)?;
    link(main, Vec::new(), statics, resolver)
}

fn parse_library(
    source: &ModuleSource,
    uri: &str,
    statics: &StaticContext,
) -> Result<Module> {
    let mut sc = StaticContext::new();
    sc.set_xpath31_compatibility(statics.is_xpath31());
    sc.set_xml11(statics.is_xml11());
    sc.set_max_nesting(statics.max_nesting());
    sc.set_base_uri(source.location.as_deref().or(statics.base_uri()));
    let module = prolog::parse(&normalize(&source.text, statics), &sc)?;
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

    let record_checks = link_types_and_ctors(&mut modules)?;
    #[cfg(feature = "xml")]
    link_schemas(&mut modules, statics, resolver)?;

    let mut functions: BTreeMap<(Key, usize), &Function> = BTreeMap::new();
    let mut variables: BTreeMap<Key, &Variable> = BTreeMap::new();
    for m in &modules {
        for f in &m.functions {
            for arity in f.min_arity()..=f.max_arity() {
                let key = (key(&f.name), arity);
                if functions.insert(key, f).is_some() {
                    return Err(error(
                        ErrorCode::Xqst0034,
                        "a function is declared twice",
                    ));
                }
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
            for (_, args) in &f.annotations {
                for a in args {
                    checker.expr(a)?;
                }
            }
            for p in &f.params {
                checker.ty(p.ty.as_ref())?;
                if let Some(default) = &p.default {
                    if f.ctor.is_none() {
                        checker.expr(default)?;
                    }
                }
            }
            checker.scope = f.params.iter().map(|p| p.name.clone()).collect();
            if let Some(body) = &f.body {
                if f.ctor.is_none() {
                    checker.expr(body)?;
                }
            }
            checker.scope.clear();
        }
        for (mi, fields, checks) in &record_checks {
            if core::ptr::eq(&modules[*mi], m) {
                for f in fields {
                    checker.ty(Some(&f.ty))?;
                    if let Some(def) = &f.default {
                        checker.expr(def)?;
                    }
                }
                for c in checks {
                    checker.expr(c)?;
                }
            }
        }
        for v in &m.variables {
            checker.ty(v.ty.as_ref())?;
            // A function may use the variable, but not its own value.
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
            if m.statics.is_static_typing() {
                crate::xpath::eval::static_type::check_expr(body, &m.statics)?;
            }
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
            let range = f.min_arity()..=f.max_arity();
            let f = Rc::new(f);
            for arity in range {
                let key = (key(&f.name), arity);
                program.functions.insert(key, f.clone());
            }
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

enum ContextState {
    Pending,
    Running,
    Ready(Option<Sequence>),
}

/// One evaluation of a program.
pub(crate) struct Instance {
    program: Rc<Program>,
    globals: RefCell<Vec<Global>>,
    external: Vec<(OwnedName, Sequence)>,
    context: RefCell<ContextState>,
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
            context: RefCell::new(ContextState::Pending),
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
        let supplied = ctx.context_value();
        let value = self.program.context_items.iter().find(|c| {
            c.value.is_some() && (!c.external || supplied.is_none())
        });
        *self.context.borrow_mut() = ContextState::Running;
        let mut item = match value.and_then(|c| Some((c, c.value.as_ref()?))) {
            Some((c, expr)) => {
                let inner = out.without_focus().with_static_rc(&c.statics);
                let v = eval_expr(expr, &inner, Some(self))?;
                if !c.sequence && v.len() != 1 {
                    return Err(error(
                        ErrorCode::Xpty0004,
                        "the context item is one item",
                    ));
                }
                Some(v)
            }
            None => supplied,
        };
        for c in &self.program.context_items {
            match &item {
                Some(v) => {
                    if !c.sequence && v.len() != 1 {
                        return Err(error(
                            ErrorCode::Xpty0004,
                            "the context item is one item",
                        ));
                    }
                    if let Some(ty) = &c.ty {
                        item = Some(check_type(v, ty, &out)?);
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
        *self.context.borrow_mut() = ContextState::Ready(item.clone());
        Ok(match item {
            Some(v) => out.with_context_value(v),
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
        if let ContextState::Ready(Some(v)) = &*self.context.borrow() {
            inner = inner.with_context_value(v.clone());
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

    fn item_arity(
        &self,
        f: &Rc<Function>,
        arity: usize,
        focus: Option<(Sequence, usize, usize)>,
    ) -> Item {
        let declared = DeclaredFunction {
            instance: self.me.upgrade().expect("a running query"),
            function: f.clone(),
            arity,
            focus,
        };
        Item::Function(XdmFunction::new(Some(f.name.clone()), arity, declared))
    }

    fn find_for_kw(&self, name: &OwnedName) -> Option<&Rc<Function>> {
        let k = key(name);
        self.program
            .functions
            .iter()
            .find(|((n, _), _)| n == &k)
            .map(|(_, f)| f)
    }
}

/// A declared function that is about to be called.
pub(crate) struct Invocation<'d, 'g> {
    pub(crate) instance: Rc<Instance>,
    pub(crate) function: Rc<Function>,
    /// `None` for an argument that takes its default.
    args: Vec<Option<Sequence>>,
    /// The focus for the defaults, if not that of the caller.
    focus: Option<Option<(Sequence, usize, usize)>>,
    pub(crate) ctx: Rc<DynamicContext<'d, 'g>>,
}

impl<'d, 'g> Invocation<'d, 'g> {
    /// The state of the call at its start. `instance` and `f` are its
    /// own.
    pub(crate) fn start<'a>(
        self,
        instance: &'a Instance,
        f: &'a Function,
    ) -> Result<Box<dyn Work<'a, 'd, 'g> + 'a>>
    where
        'd: 'a,
        'g: 'a,
    {
        let Some(body) = &f.body else {
            return Err(error(
                ErrorCode::Xpdy0130,
                "external functions are not supported",
            ));
        };
        let mut inner = self.ctx.without_focus().with_static_rc(&f.statics);
        inner.clear_vars();
        if !instance.trusted {
            inner = inner.sandbox();
        }
        Ok(Box::new(Invoked {
            instance,
            f,
            body,
            args: self.args.into_iter(),
            at: 0,
            ctx: self.ctx,
            inner: Rc::new(inner),
            focus: self.focus,
            fields: XdmMap::new(),
            runs: false,
        }))
    }
}

/// A call of a declared function.
struct Invoked<'a, 'd, 'g> {
    instance: &'a Instance,
    f: &'a Function,
    body: &'a Expr,
    args: alloc::vec::IntoIter<Option<Sequence>>,
    /// The parameter that is next.
    at: usize,
    /// The context of the caller.
    ctx: Rc<DynamicContext<'d, 'g>>,
    inner: Rc<DynamicContext<'d, 'g>>,
    focus: Option<Option<(Sequence, usize, usize)>>,
    /// What a record constructor has so far.
    fields: XdmMap,
    /// Whether the body is evaluated.
    runs: bool,
}

impl<'d, 'g> Invoked<'_, 'd, 'g> {
    /// The context for the defaults of parameters.
    fn defaults(&self) -> DynamicContext<'d, 'g> {
        let mut ctx = match &self.focus {
            Some(focus) => self.ctx.with_focus_snapshot(focus.clone()),
            None => (*self.ctx).clone(),
        }
        .with_static_rc(&self.f.statics);
        ctx.clear_vars();
        if self.instance.trusted { ctx } else { ctx.sandbox() }
    }
}

impl<'a, 'd, 'g> Work<'a, 'd, 'g> for Invoked<'a, 'd, 'g> {
    fn next(
        &mut self,
        mut value: Option<Sequence>,
    ) -> Result<Stage<'a, 'd, 'g>> {
        let f = self.f;
        if let (true, Some(value)) = (self.runs, &value) {
            let ret = f.ret.as_ref();
            return function_conversion(value, ret, &self.inner)
                .map(Stage::Done);
        }
        while let Some(p) = f.params.get(self.at) {
            let given = value.take().or_else(|| self.args.next().flatten());
            let raw = match (given, &p.default, &f.ctor) {
                (Some(raw), ..) => raw,
                (None, Some(e), _) => {
                    return Ok(Stage::Eval(e, Cx::from(self.defaults())));
                }
                (None, None, Some(Ctor::Type(_))) => Sequence::empty(),
                (None, None, _) => {
                    return Err(error(
                        ErrorCode::Xpty0004,
                        "wrong number of arguments",
                    ));
                }
            };
            self.at += 1;
            if let Some(Ctor::Type(ty)) = &f.ctor {
                return cast_to_item_type(&raw, ty, &self.ctx)
                    .map(Stage::Done);
            }
            let value = function_conversion(&raw, p.ty.as_ref(), &self.inner)?;
            if f.ctor.is_some() {
                let key = Atomic::string(p.name.as_name().local_name());
                self.fields.insert(key, value);
            } else {
                Rc::make_mut(&mut self.inner).bind_var(p.name.clone(), value);
            }
        }
        if let Some(Ctor::Record(name)) = &f.ctor {
            let map = core::mem::take(&mut self.fields);
            let host = Some(self.instance as _);
            let record = relabel_record(map, name, &self.inner, host)?;
            return Ok(Stage::Done(Sequence::one(record)));
        }
        let cx = Cx::Made(self.inner.clone());
        if f.ret.is_none() {
            return Ok(Stage::Last(self.body, cx));
        }
        self.runs = true;
        Ok(Stage::Eval(self.body, cx))
    }
}

/// A declared function, for the evaluator's loop.
pub struct Declared {
    pub(crate) instance: Rc<Instance>,
    pub(crate) function: Rc<Function>,
}

impl Declared {
    /// Prepares a call in a context that counts it.
    pub(crate) fn invoke<'d, 'g>(
        self,
        args: Vec<Option<Sequence>>,
        ctx: Rc<DynamicContext<'d, 'g>>,
    ) -> Invocation<'d, 'g> {
        let Declared { instance, function } = self;
        Invocation { instance, function, args, focus: None, ctx }
    }
}

impl<'g> HostFunctions<'g> for Instance {
    fn declared(&self, name: &OwnedName, arity: usize) -> Option<Declared> {
        let f = self.program.functions.get(&(key(name), arity))?;
        Some(Declared { instance: self.me.upgrade()?, function: f.clone() })
    }

    fn call(
        &self,
        name: &OwnedName,
        args: &[Sequence],
        ctx: &DynamicContext<'_, 'g>,
    ) -> Option<Result<Sequence>> {
        let f = HostFunctions::<'g>::declared(self, name, args.len())?;
        let args = args.iter().cloned().map(Some).collect();
        Some(ctx.enter_call().and_then(|ctx| {
            eval_invocation(f.invoke(args, Rc::new(ctx)), Some(self))
        }))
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
        Some(self.item_arity(f, arity, None))
    }

    fn function_in(
        &self,
        name: &OwnedName,
        arity: usize,
        ctx: &DynamicContext<'_, 'g>,
    ) -> Option<Item> {
        let f = self.program.functions.get(&(key(name), arity))?;
        Some(self.item_arity(f, arity, ctx.focus_snapshot()))
    }

    fn parameter_info(
        &self,
        name: &OwnedName,
        arg_count: usize,
        _sc: &StaticContext,
    ) -> Option<Vec<(OwnedName, bool)>> {
        let f = self
            .program
            .functions
            .get(&(key(name), arg_count))
            .or_else(|| self.find_for_kw(name))?;
        Some(
            f.params
                .iter()
                .map(|p| (p.name.clone(), p.default.is_some()))
                .collect(),
        )
    }

    fn call_with_defaults(
        &self,
        name: &OwnedName,
        args: &[Option<Sequence>],
        ctx: &DynamicContext<'_, 'g>,
    ) -> Option<Result<Sequence>> {
        let f = self
            .program
            .functions
            .get(&(key(name), args.len()))
            .or_else(|| self.find_for_kw(name))?;
        let f = Declared { instance: self.me.upgrade()?, function: f.clone() };
        Some(ctx.enter_call().and_then(|ctx| {
            eval_invocation(f.invoke(args.to_vec(), Rc::new(ctx)), Some(self))
        }))
    }
}

/// The payload of a function item for a declared function.
pub(crate) struct DeclaredFunction {
    instance: Rc<Instance>,
    function: Rc<Function>,
    arity: usize,
    focus: Option<(Sequence, usize, usize)>,
}

impl DeclaredFunction {
    /// Prepares a call in a context that counts it.
    pub(crate) fn call<'d, 'g>(
        &self,
        args: Vec<Sequence>,
        ctx: Rc<DynamicContext<'d, 'g>>,
    ) -> Result<Invocation<'d, 'g>> {
        if args.len() != self.arity {
            return Err(error(
                ErrorCode::Xpty0004,
                "wrong number of arguments",
            ));
        }
        Ok(Invocation {
            instance: self.instance.clone(),
            function: self.function.clone(),
            args: args.into_iter().map(Some).collect(),
            focus: Some(self.focus.clone()),
            ctx,
        })
    }

    pub(crate) fn signature(
        &self,
    ) -> (&prolog::Params, Option<&SequenceType>) {
        (&self.function.params, self.function.ret.as_ref())
    }

    pub(crate) fn same_as(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.instance, &other.instance)
            && Rc::ptr_eq(&self.function, &other.function)
            && self.arity == other.arity
            && (self.arity == self.function.params.len()
                || self.focus == other.focus)
    }

    pub(crate) fn annotations(
        &self,
        ctx: &DynamicContext<'_, '_>,
    ) -> Result<Sequence> {
        let mut inner =
            ctx.without_focus().with_static_rc(&self.function.statics);
        inner.clear_vars();
        if !self.instance.trusted {
            inner = inner.sandbox();
        }
        let mut out = Sequence::empty();
        for (name, args) in &self.function.annotations {
            let mut val = Sequence::empty();
            for expr in args {
                let seq = eval_expr(expr, &inner, Some(&*self.instance))?;
                for atom in
                    inner.docs().atomize_sequence(&seq, inner.atomization())?
                {
                    val.push(Item::from(atom));
                }
            }
            let mut map = XdmMap::new();
            map.insert(Atomic::QName(name.clone()), val);
            out.push(Item::from(map));
        }
        Ok(out)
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
    if content.is_none() && ctx.is_sandboxed() {
        return Err(crate::xpath::eval::untrusted(&uri));
    }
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
    let start = match (
        option("context-value").filter(|_| !xpath31),
        option("context-item").and_then(Sequence::first),
    ) {
        (Some(v), _) => ctx.clone().with_context_value(v.clone()),
        (_, Some(item)) => ctx.clone().with_context_item(item.clone()),
        _ => ctx.without_focus(),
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
    for ((_, arity), f) in &program.functions {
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
            Atomic::integer(*arity as i64),
            Sequence::one(instance.item_arity(f, *arity, None)),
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
