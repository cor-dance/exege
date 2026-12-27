// Functions that read documents and text (F&O 4.0 §17).
#[cfg(feature = "xml")]
use crate::xdm::Detached;
use super::native::{Call, Options};
use super::*;

const PARSING: [(&str, &str); 9] = [
    ("trust-external", "xs:boolean?"),
    ("dtd-validation", "xs:boolean?"),
    ("stable", "xs:boolean?"),
    ("strip-space", "xs:string?"),
    ("xinclude", "xs:boolean?"),
    ("xsd-validation", "xs:string?"),
    ("use-xsi-schema-location", "xs:boolean?"),
    ("retain-location", "xs:boolean?"),
    ("base-uri", "xs:anyURI?"),
];

const TEXT: [(&str, &str); 3] = [
    ("encoding", "xs:string?"),
    ("normalize-newlines", "xs:boolean?"),
    ("fallback", "xs:boolean?"),
];

const TEXT_LINES: [(&str, &str); 2] =
    [("encoding", "xs:string?"), ("fallback", "xs:boolean?")];

const COLLECTION: [(&str, &str); 13] = [
    ("stable", "xs:boolean?"),
    ("form", "xs:string?"),
    ("recursive", "xs:boolean?"),
    ("ignore-errors", "xs:boolean?"),
    ("match", "xs:string?"),
    ("match-flags", "xs:string?"),
    ("file-extensions", "map(xs:string, xs:string)?"),
    ("xml-options", "map(*)?"),
    ("json-options", "map(*)?"),
    ("text-options", "map(*)?"),
    ("html-options", "map(*)?"),
    ("csv-options", "map(*)?"),
    ("encoding", "xs:string?"),
];

pub(super) fn call(name: &str, c: &Call<'_, '_, '_>) -> Result<Sequence> {
    let vals = c.vals;
    match name {
        "doc" => {
            let o = parsing(c, &["base-uri"])?;
            doc(c, &o)
        }
        "doc-available" => {
            let o = parsing(c, &["base-uri"])?;
            Ok(native::truth(doc(c, &o).is_ok_and(|d| !d.is_empty())))
        }
        "parse-xml" => {
            let o = parsing(c, &["stable"])?;
            let Some(text) = input(c, None)? else {
                return Ok(Sequence::empty());
            };
            document(&text, &o, false, None, c)
        }
        "parse-xml-fragment" => {
            let o = c.options(
                1,
                &[
                    ("base-uri", "xs:anyURI?"),
                    ("strip-space", "xs:string?"),
                    ("retain-location", "xs:boolean?"),
                ],
            )?;
            let Some(text) = input(c, None)? else {
                return Ok(Sequence::empty());
            };
            document(&text, &o, true, None, c)
        }
        "unparsed-text" => Ok(match text(c)? {
            Some(s) => native::text(&s),
            None => Sequence::empty(),
        }),
        "unparsed-text-lines" => {
            if let Some(Item::Map(m)) = vals[1].first() {
                native::options(m, &TEXT_LINES, c.ctx)?;
            }
            let s = text(c)?.unwrap_or_default();
            let s = s.replace("\r\n", "\n").replace('\r', "\n");
            let s = s.strip_suffix('\n').unwrap_or(&s);
            if s.is_empty() {
                return Ok(Sequence::empty());
            }
            Ok(s.split('\n').map(|l| Item::from(Atomic::string(l))).collect())
        }
        "unparsed-text-available" => match text(c) {
            Ok(s) => Ok(native::truth(s.is_some())),
            Err(e) => match e.code() {
                ErrorCode::Fout1170
                | ErrorCode::Fout1190
                | ErrorCode::Fout1200 => Ok(native::truth(false)),
                _ => Err(e),
            },
        },
        "unparsed-binary" => Ok(match c.string(0) {
            Some(uri) => Atomic::Base64Binary(bytes(&uri, c)?.into()).into(),
            None => Sequence::empty(),
        }),
        "json-doc" => {
            jsonfn::check_options(&vals[1], c.ctx)?;
            c.engine("json-doc", 2)
        }
        "collection" | "uri-collection" => {
            let o = c.options(1, &COLLECTION)?;
            let found = c.engine(name, usize::from(!vals[0].is_empty()))?;
            let Some(pattern) = o.string("match") else { return Ok(found) };
            let flags = o.string("match-flags").unwrap_or_default();
            let re = crate::xpath::regex::Regex::compile(&pattern, &flags)?;
            let mut out = Sequence::empty();
            for item in found.iter() {
                let uri = match item {
                    Item::Node(Node::Dom { doc, id }) => {
                        uri::base_uri(&c.ctx.view(*doc)?, *id)
                    }
                    item => Some(c.ctx.item_string(item)?),
                };
                if uri.is_some_and(|u| re.is_match(&u)) {
                    out.push(item.clone());
                }
            }
            Ok(out)
        }
        "parse-html" | "html-doc" => html(name, c),
        "invisible-xml" => ixml::call(c),
        "system-properties" => Ok(properties()),
        "xsd-validator" => {
            let o = c.options(
                0,
                &[
                    ("trust-external", "xs:boolean?"),
                    ("use-imported-schema", "xs:boolean?"),
                    ("schema", "(document-node() | element())*"),
                    ("target-namespace", "xs:anyURI?"),
                    ("schema-location", "xs:anyURI*"),
                    ("use-xsi-schema-location", "xs:boolean?"),
                    ("xsd-version", "item()?"),
                    ("validation-mode", "xs:string?"),
                    ("type", "item()?"),
                    ("return-typed-node", "xs:boolean?"),
                    ("return-error-details", "xs:boolean?"),
                ],
            )?;
            #[cfg(not(feature = "xml"))]
            {
                let _ = o;
                return Err(Error::new(
                    ErrorCode::Fodc0009,
                    "XSD validation requires feature xml",
                ));
            }
            #[cfg(feature = "xml")]
            xsd_validator(&o, c)
        }
        _ => Err(Error::new(
            ErrorCode::Xpst0017,
            format!("fn:{name} is not supported"),
        )),
    }
}

/// The internal function that runs `fn:xsd-validator`.
#[cfg(feature = "xml")]
pub(in crate::xpath::eval) const XSD_VALIDATE: &str = "xsd-validate";

#[cfg(feature = "xml")]
struct XsdValidatorConfig {
    schema: Option<alloc::sync::Arc<exi::grammar::GrammarSet>>,
    mode: exi::validate::ValidationMode,
    type_name: Option<OwnedName>,
    return_typed_node: bool,
    return_error_details: bool,
}

#[cfg(feature = "xml")]
fn serialize_schema_node(
    view: &crate::xdm::TreeView<'_, '_>,
    id: NodeId,
) -> Result<Vec<u8>> {
    use exi::xml::{PrefixPolicy, XmlWriter, XmlWriterConfig};
    let el = match view.kind(id) {
        Some(XdmNodeKind::Document) => view
            .children(id)
            .into_iter()
            .find(|&c| view.kind(c) == Some(XdmNodeKind::Element))
            .ok_or_else(|| {
                Error::new(ErrorCode::Fodc0009, "schema document has no element")
            })?,
        Some(XdmNodeKind::Element) => id,
        _ => {
            return Err(Error::new(
                ErrorCode::Xpty0004,
                "schema must be a document or element node",
            ));
        }
    };
    let mut w = XmlWriter::new(
        Vec::new(),
        XmlWriterConfig::new().prefixes(PrefixPolicy::FromEvents),
    );
    view.document().write_subtree(el, &mut w)?;
    w.end_document()?;
    Ok(w.into_sink())
}

#[cfg(feature = "xml")]
fn xsd_validator(
    o: &Options,
    c: &Call<'_, '_, '_>,
) -> Result<Sequence> {
    const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";
    const BUILTIN_XML_XSD: &[u8] = br#"<xs:schema xmlns:xs="http://www.w3.org/2001/XMLSchema" targetNamespace="http://www.w3.org/XML/1998/namespace">
  <xs:attribute name="lang" type="xs:string"/>
  <xs:attribute name="space" type="xs:NCName"/>
  <xs:attribute name="base" type="xs:anyURI"/>
  <xs:attribute name="id" type="xs:ID"/>
</xs:schema>"#;

    if let Some(v) = o.get("xsd-version").and_then(Sequence::first) {
        let s = match v {
            Item::Atomic(a) => a.to_xpath_string(),
            _ => {
                return Err(Error::new(
                    ErrorCode::Xpty0004,
                    "option 'xsd-version' must be a string or number",
                ));
            }
        };
        if s != "1.0" && s != "1" && s != "1.1" {
            return Err(Error::new(
                ErrorCode::Fodc0008,
                format!("unsupported xsd-version '{s}'"),
            ));
        }
    }
    let type_name = match o.get("type").and_then(Sequence::first) {
        None => None,
        Some(Item::Atomic(Atomic::QName(q))) => Some(q.clone()),
        Some(_) => {
            return Err(Error::new(
                ErrorCode::Xpty0004,
                "option 'type' must be an xs:QName",
            ));
        }
    };
    let mode = match o.string("validation-mode").as_deref() {
        None | Some("strict") => exi::validate::ValidationMode::Strict,
        Some("lax") => exi::validate::ValidationMode::Lax,
        Some("by-type") if type_name.is_some() => {
            exi::validate::ValidationMode::Strict
        }
        Some(other) => {
            return Err(Error::new(
                ErrorCode::Fodc0008,
                format!("unknown validation-mode '{other}'"),
            ));
        }
    };
    let return_typed_node = o.boolean("return-typed-node", true);
    let return_error_details = o.boolean("return-error-details", false);
    let use_imported = o.boolean("use-imported-schema", true);

    let schema_docs: Vec<(String, Vec<u8>)> = match o.get("schema") {
        Some(seq) if !seq.is_empty() => {
            let mut out = Vec::new();
            for (i, item) in seq.iter().enumerate() {
                let Item::Node(Node::Dom { doc, id }) = item else {
                    return Err(Error::new(
                        ErrorCode::Xpty0004,
                        "option 'schema' expects document or element nodes",
                    ));
                };
                let view = c.ctx.view(*doc)?;
                let bytes = serialize_schema_node(&view, *id)?;
                out.push((format!("__dyn_schema_{i}.xsd"), bytes));
            }
            out
        }
        #[cfg(feature = "xquery")]
        _ => {
            let mut out = Vec::new();
            if let (Some(seq), Some(resolver)) =
                (o.get("schema-location"), c.ctx.modules.as_ref())
            {
                let locs: Vec<String> = seq
                    .iter()
                    .filter_map(|it| it.as_atomic().map(Atomic::to_xpath_string))
                    .collect();
                for (loc, bytes) in resolver.schemas("", &locs)? {
                    if !out.iter().any(|(u, _)| u == &loc) {
                        out.push((loc, bytes));
                    }
                }
                for loc in &locs {
                    for (u, bytes) in resolver.schemas(loc, &locs)? {
                        if !out.iter().any(|(k, _)| k == &u) {
                            out.push((u, bytes));
                        }
                    }
                }
            }
            out
        }
        #[cfg(not(feature = "xquery"))]
        _ => Vec::new(),
    };

    let schema = if !schema_docs.is_empty() {
        let mut compiler = exi::xsd::XsdCompiler::new();
        let mut roots = Vec::new();
        let mut has_xml = false;
        let strings = exi::strings::GlobalStrings::new(
            exi::strings::GlobalConfig::new(),
        )?;
        for (loc, bytes) in &schema_docs {
            if let Ok(d) = Document::parse_xml(&strings, bytes) {
                if d.root()
                    .and_then(|r| d.attribute(r, "targetNamespace"))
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
            compiler =
                compiler.document("__builtin_xml.xsd", BUILTIN_XML_XSD);
            roots.push("__builtin_xml.xsd");
        }
        Some(alloc::sync::Arc::new(
            compiler
                .compile_documents(roots)
                .map_err(|e| Error::new(ErrorCode::Fodc0009, e.to_string()))?,
        ))
    } else if use_imported {
        c.ctx.static_ctx.schema().cloned()
    } else {
        None
    };

    if let Some(ref q) = type_name {
        const XS_NS: &str = "http://www.w3.org/2001/XMLSchema";
        let n = q.as_name();
        let builtin = n.uri() == XS_NS
            && (matches!(
                n.local_name(),
                "untyped" | "anyType" | "anySimpleType"
            ) || crate::xpath::eval::functions::available(
                XS_NS,
                n.local_name(),
                1,
            ));
        let in_schema = schema
            .as_deref()
            .is_some_and(|s| s.has_type(n.uri(), n.local_name()));
        if !builtin && !in_schema {
            return Err(Error::new(
                ErrorCode::Xqst0104,
                format!("unknown schema type {}", n.local_name()),
            ));
        }
    }

    let cfg = XdmFunction::new(
        None,
        0,
        XsdValidatorConfig {
            schema,
            mode,
            type_name,
            return_typed_node,
            return_error_details,
        },
    );
    let name = OwnedName::new(rng::INTERNAL_NS, XSD_VALIDATE);
    let target = Item::Function(XdmFunction::new(
        Some(name.clone()),
        2,
        Callable::Named {
            name,
            arity: 2,
            static_ctx: StaticContext::new(),
            focus: None,
            sandboxed: false,
        },
    ));
    let bound = vec![Some(Item::Function(cfg).into()), None];
    Ok(Sequence::one(Item::Function(XdmFunction::new(
        None,
        1,
        Callable::Partial { target, bound },
    ))))
}

#[cfg(feature = "xml")]
pub(in crate::xpath::eval) fn xsd_validate(
    vals: &[Sequence],
    ctx: &DynamicContext<'_, '_>,
) -> Result<Sequence> {
    use exi::grammar::GrammarSet;
    const XS_NS: &str = "http://www.w3.org/2001/XMLSchema";

    let Some(Item::Function(holder)) = vals[0].first() else {
        return Err(Error::new(ErrorCode::Xpty0004, "missing validator config"));
    };
    let Some(cfg) = holder.downcast_ref::<XsdValidatorConfig>() else {
        return Err(Error::new(ErrorCode::Xpty0004, "invalid validator config"));
    };
    if vals[1].is_empty() {
        return Ok(Sequence::empty());
    }
    if vals[1].len() != 1 {
        return Err(Error::new(
            ErrorCode::Xpty0004,
            "xsd-validator expects a single document, element, or attribute node",
        ));
    }
    let Some(Item::Node(Node::Dom { doc: src_doc, id: src_node })) =
        vals[1].first()
    else {
        return Err(Error::new(
            ErrorCode::Xpty0004,
            "xsd-validator expects a document, element, or attribute node",
        ));
    };
    let view = ctx.view(*src_doc)?;
    let kind = view.kind(*src_node);
    if kind == Some(XdmNodeKind::Attribute) {
        let builtin;
        let set = match cfg.schema.as_deref() {
            Some(s) => s,
            None => {
                builtin = GrammarSet::builtin_types().map_err(|e| {
                    Error::new(ErrorCode::Fodc0009, e.to_string())
                })?;
                &builtin
            }
        };
        let aname = view.node_name(*src_node).ok_or_else(|| {
            Error::new(ErrorCode::Xpty0004, "attribute has no name")
        })?;
        let text = view.string_value(*src_node);
        let st_info = match &cfg.type_name {
            Some(q) => {
                let qn = q.as_name();
                set.simple_type_id(qn.uri(), qn.local_name())
                    .map(|st| (st, Some(q.clone())))
            }
            None => set.global_attribute(aname.uri(), aname.local_name()),
        };
        let mut m = XdmMap::new();
        let ok = match st_info {
            Some((st, _)) => set.check_simple_value(st, &text),
            None if cfg.mode == exi::validate::ValidationMode::Lax => {
                Ok(exi::OwnedValue::Str(text.clone().into()))
            }
            None => Err(exi::Error::new(
                exi::ErrorKind::Unencodable,
                "undeclared attribute",
            )),
        };
        match ok {
            Ok(_) => {
                m.insert(Atomic::string("is-valid"), native::truth(true));
                if cfg.return_typed_node {
                    let mut doc = Document::new(
                        ctx.docs.strings().ok_or_else(|| {
                            Error::new(ErrorCode::Fodc0009, "no string table")
                        })?,
                    );
                    let holder = doc.new_element("_exege_fragment")?;
                    doc.set_root(holder)?;
                    let _ = doc.set_attribute(holder, aname, &text);
                    let Some(attr_id) = doc
                        .attribute_node(holder, (aname.uri(), aname.local_name()))
                    else {
                        return Err(Error::new(
                            ErrorCode::Fodc0009,
                            "cannot construct attribute node",
                        ));
                    };
                    let mut types = BTreeMap::new();
                    if let Some((_, Some(tn))) = st_info {
                        types.insert(attr_id, tn);
                    }
                    let doc_id = ctx.docs.store_detached(
                        doc,
                        false,
                        None,
                        Detached {
                            holder: true,
                            types,
                            schema: cfg.schema.clone(),
                            ..Default::default()
                        },
                    );
                    m.insert(
                        Atomic::string("typed-node"),
                        Sequence::one(Item::from(Node::dom(doc_id, attr_id))),
                    );
                }
            }
            Err(e) => {
                m.insert(Atomic::string("is-valid"), native::truth(false));
                if cfg.return_error_details {
                    let mut err = XdmMap::new();
                    err.insert(
                        Atomic::string("description"),
                        native::text(&e.to_string()),
                    );
                    m.insert(
                        Atomic::string("error-details"),
                        Sequence::one(Item::from(err)),
                    );
                }
            }
        }
        return Ok(Sequence::one(Item::from(m)));
    }
    let is_doc = match kind {
        Some(XdmNodeKind::Document) => true,
        Some(XdmNodeKind::Element) => false,
        _ => {
            return Err(Error::new(
                ErrorCode::Xpty0004,
                "xsd-validator expects a document or element node",
            ));
        }
    };
    let Some(strings) = ctx.docs.strings() else {
        return Err(Error::new(ErrorCode::Fodc0009, "no string table"));
    };
    let mut doc = Document::new(strings);
    if let Some(u) = view.base_uri {
        doc.set_url(u);
    }
    let (el_id, ret_id) = if is_doc {
        let mut orig_el = None;
        let mut children = Vec::new();
        for ch in view.children(*src_node) {
            if view.kind(ch) == Some(XdmNodeKind::Element) {
                if orig_el.is_some() {
                    return Err(Error::new(
                        ErrorCode::Xpty0004,
                        "validated document has multiple element children",
                    ));
                }
                orig_el = Some(ch);
                children.push(ch);
            } else if view.kind(ch) == Some(XdmNodeKind::Text) {
                let t = view.string_value(ch);
                if !t
                    .bytes()
                    .all(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r'))
                {
                    return Err(Error::new(
                        ErrorCode::Xpty0004,
                        "validated document has non-whitespace text",
                    ));
                }
            } else if matches!(
                view.kind(ch),
                Some(XdmNodeKind::Comment | XdmNodeKind::ProcessingInstruction)
            ) {
                children.push(ch);
            }
        }
        let Some(orig_el) = orig_el else {
            let mut m = XdmMap::new();
            m.insert(Atomic::string("is-valid"), native::truth(false));
            if cfg.return_error_details {
                let mut err = XdmMap::new();
                err.insert(
                    Atomic::string("description"),
                    native::text("document has no element child"),
                );
                m.insert(
                    Atomic::string("error-details"),
                    Sequence::one(Item::from(err)),
                );
            }
            return Ok(Sequence::one(Item::from(m)));
        };
        let mut copied_el = None;
        for ch in children {
            let copy = doc.import(view.document(), ch, true)?;
            if ch == orig_el {
                doc.set_root(copy)?;
                copied_el = Some(copy);
            } else {
                doc.append_child(doc.document_node(), copy)?;
            }
        }
        (copied_el.unwrap(), doc.document_node())
    } else {
        let copy = doc.import(view.document(), *src_node, true)?;
        for ns in view.namespace_nodes(*src_node) {
            let prefix = ns.prefix().unwrap_or("");
            if prefix != "xml"
                && doc.search_ns(copy, (!prefix.is_empty()).then_some(prefix))
                    != Some(ns.uri())
            {
                let _ = doc.declare_ns(
                    copy,
                    (!prefix.is_empty()).then_some(prefix),
                    ns.uri(),
                );
            }
        }
        (copy, copy)
    };

    let builtin;
    let set = match cfg.schema.as_deref() {
        Some(s) => s,
        None => {
            builtin = GrammarSet::builtin_types()
                .map_err(|e| Error::new(ErrorCode::Fodc0009, e.to_string()))?;
            &builtin
        }
    };
    let grammars = set
        .attach(strings)
        .map_err(|e| Error::new(ErrorCode::Fodc0009, e.to_string()))?;
    let expected_type = match &cfg.type_name {
        Some(q) => {
            let n = q.as_name();
            if n.uri() == XS_NS
                && matches!(
                    n.local_name(),
                    "untyped" | "anyType" | "anySimpleType"
                )
            {
                let mut m = XdmMap::new();
                m.insert(Atomic::string("is-valid"), native::truth(true));
                if cfg.return_typed_node {
                    let mut types = BTreeMap::new();
                    types.insert(el_id, q.clone());
                    let doc_id = ctx.docs.store_detached(
                        doc,
                        false,
                        None,
                        Detached {
                        types,
                        schema: cfg.schema.clone(),
                        ..Default::default()
                    },
                    );
                    m.insert(
                        Atomic::string("typed-node"),
                        Sequence::one(Item::from(Node::dom(doc_id, ret_id))),
                    );
                }
                return Ok(Sequence::one(Item::from(m)));
            }
            set.type_id(n.uri(), n.local_name())
        }
        None => None,
    };

    let mut m = XdmMap::new();
    match doc.validate_node(el_id, &grammars, cfg.mode, expected_type) {
        Ok(res) => {
            m.insert(Atomic::string("is-valid"), native::truth(true));
            if cfg.return_typed_node {
                let mut types = BTreeMap::new();
                for (nid, tn) in
                    res.element_types.into_iter().chain(res.attribute_types)
                {
                    types.insert(nid, tn);
                }
                let doc_id = ctx.docs.store_detached(
                    doc,
                    false,
                    None,
                    Detached {
                        types,
                        schema: cfg.schema.clone(),
                        ..Default::default()
                    },
                );
                m.insert(
                    Atomic::string("typed-node"),
                    Sequence::one(Item::from(Node::dom(doc_id, ret_id))),
                );
            }
        }
        Err(e) => {
            m.insert(Atomic::string("is-valid"), native::truth(false));
            if cfg.return_error_details {
                let mut err = XdmMap::new();
                err.insert(
                    Atomic::string("description"),
                    native::text(&e.to_string()),
                );
                m.insert(
                    Atomic::string("error-details"),
                    Sequence::one(Item::from(err)),
                );
            }
        }
    }
    Ok(Sequence::one(Item::from(m)))
}

/// Reads the options of an XML parser, which must be those that this
/// one can follow.
fn parsing(c: &Call<'_, '_, '_>, without: &[&str]) -> Result<Options> {
    let spec: Vec<_> =
        PARSING.into_iter().filter(|(n, _)| !without.contains(n)).collect();
    let o = c.options(1, &spec)?;
    if let Some(v) = o.string("xsd-validation") {
        let known = match v.strip_prefix("type ") {
            Some(name) => crate::xpath::eval::ncname(
                name.trim().rsplit([':', '}']).next().unwrap_or_default(),
            ),
            None => matches!(&*v, "strict" | "lax" | "skip"),
        };
        if !known {
            return Err(Error::new(
                ErrorCode::Fodc0008,
                format!("unknown xsd-validation '{v}'"),
            ));
        }
        #[cfg(not(feature = "xml"))]
        if v != "skip" {
            return Err(Error::new(
                ErrorCode::Fodc0009,
                "XSD validation is not supported",
            ));
        }
    }
    Ok(o)
}

/// Whether to strip white space, from the `strip-space` option.
fn strips(o: &Options) -> Result<bool> {
    match o.string("strip-space").as_deref() {
        None | Some("none" | "conditional") => Ok(false),
        Some("all") => Ok(true),
        Some(v) => Err(Error::new(
            ErrorCode::Xpty0004,
            format!("unknown strip-space '{v}'"),
        )),
    }
}

/// Under what name to keep a document read with options. No URI has
/// a space in it.
fn variant(o: &Options, uri: &str) -> Result<String> {
    let on = |name| u8::from(o.boolean(name, false));
    let xsd = o.string("xsd-validation").unwrap_or_default();
    Ok(format!(
        "{} {} {} {} {} {uri}",
        u8::from(strips(o)?),
        on("trust-external"),
        on("dtd-validation"),
        on("use-xsi-schema-location"),
        xsd.replace(' ', "_"),
    ))
}

fn doc(c: &Call<'_, '_, '_>, o: &Options) -> Result<Sequence> {
    let strip = strips(o)?;
    let Some(uri) = c.string(0) else { return Ok(Sequence::empty()) };
    let include = o.boolean("xinclude", false);
    let xsd = o.string("xsd-validation").is_some_and(|v| v != "skip");
    let special = xsd
        || ["trust-external", "dtd-validation"]
            .into_iter()
            .any(|name| o.boolean(name, false));
    if !strip && !include && !special {
        return c.engine("doc", 1);
    }
    let invalid = |e: Error| Error::new(ErrorCode::Fodc0002, e.to_string());
    let base = c.ctx.static_ctx.base_uri();
    let uri = uri::resolve_ref(&uri, base).map_err(invalid)?;
    let key = variant(o, &uri)?;
    if let Some(id) = c.ctx.docs.find_url(&key) {
        let node = c.ctx.view(id)?.document_node();
        return Ok(Node::dom(id, node).into());
    }
    let data = bytes(&uri, c).map_err(invalid)?;
    let text = decode(&data, None)
        .ok_or_else(|| Error::new(ErrorCode::Fodc0002, "bad encoding"))?;
    document(&text, o, false, Some(&uri), c).map_err(|e| match e.code() {
        ErrorCode::Fodc0006 | ErrorCode::Fodc0014 => invalid(e),
        _ => e,
    })
}

/// The text of a string or of encoded bytes in the first argument.
fn input(
    c: &Call<'_, '_, '_>,
    encoding: Option<&str>,
) -> Result<Option<String>> {
    Ok(match c.atomic(0) {
        None => None,
        Some(Atomic::HexBinary(b) | Atomic::Base64Binary(b)) => {
            Some(decode(b, encoding).ok_or_else(|| {
                Error::new(ErrorCode::Fodc0006, "bytes that are not text")
            })?)
        }
        Some(a) => {
            let s = a.to_xpath_string();
            Some(s.strip_prefix('\u{feff}').unwrap_or(&s).into())
        }
    })
}

/// Decodes bytes by their byte order mark, the encoding given, or an
/// XML declaration. Otherwise they are UTF-8.
pub(super) fn decode(data: &[u8], encoding: Option<&str>) -> Option<String> {
    let wide = |data: &[u8], big: bool| {
        let units = data.chunks_exact(2).map(|b| {
            let b = [b[0], b[1]];
            if big { u16::from_be_bytes(b) } else { u16::from_le_bytes(b) }
        });
        (data.len() % 2 == 0).then_some(())?;
        char::decode_utf16(units).collect::<core::result::Result<_, _>>().ok()
    };
    match data {
        [0xef, 0xbb, 0xbf, rest @ ..] => {
            return String::from_utf8(rest.to_vec()).ok();
        }
        [0xfe, 0xff, rest @ ..] => return wide(rest, true),
        [0xff, 0xfe, rest @ ..] => return wide(rest, false),
        [0, b'<', ..] if encoding.is_none() => return wide(data, true),
        [b'<', 0, ..] if encoding.is_none() => return wide(data, false),
        _ => {}
    }
    let declared = || {
        let head = &data[..data.len().min(200)];
        let head: String = head.iter().map(|b| char::from(*b)).collect();
        let head = head.strip_prefix("<?xml")?;
        let (head, _) = head.split_once("?>")?;
        let (_, rest) = head.split_once("encoding")?;
        let rest = rest.trim_start_matches([' ', '=', '\t', '\n', '\r']);
        let quote = rest.chars().next()?;
        rest[1..].split_once(quote).map(|(name, _)| name.to_string())
    };
    let name = encoding.map(ToString::to_string).or_else(declared);
    let name = name.map(|n| n.to_ascii_lowercase());
    match name.as_deref().unwrap_or("utf-8") {
        "utf-8" | "utf8" => String::from_utf8(data.to_vec()).ok(),
        "us-ascii" | "ascii" => {
            data.is_ascii().then(|| String::from_utf8(data.to_vec()).ok())?
        }
        "iso-8859-1" | "latin1" | "latin-1" => {
            Some(data.iter().map(|b| char::from(*b)).collect())
        }
        "windows-1251" | "cp1251" => single_byte(data, &WINDOWS_1251),
        "windows-1252" | "cp1252" => single_byte(data, &WINDOWS_1252),
        "utf-16" | "utf-16be" => wide(data, true),
        "utf-16le" => wide(data, false),
        _ => None,
    }
}

/// The characters of the bytes from 0x80 on. 0 is a byte without one,
/// and the rest follow the last in order.
const WINDOWS_1251: [u16; 64] = [
    0x402, 0x403, 0x201A, 0x453, 0x201E, 0x2026, 0x2020, 0x2021, 0x20AC,
    0x2030, 0x409, 0x2039, 0x40A, 0x40C, 0x40B, 0x40F, 0x452, 0x2018, 0x2019,
    0x201C, 0x201D, 0x2022, 0x2013, 0x2014, 0, 0x2122, 0x459, 0x203A, 0x45A,
    0x45C, 0x45B, 0x45F, 0xA0, 0x40E, 0x45E, 0x408, 0xA4, 0x490, 0xA6, 0xA7,
    0x401, 0xA9, 0x404, 0xAB, 0xAC, 0xAD, 0xAE, 0x407, 0xB0, 0xB1, 0x406,
    0x456, 0x491, 0xB5, 0xB6, 0xB7, 0x451, 0x2116, 0x454, 0xBB, 0x458, 0x405,
    0x455, 0x457,
];
const WINDOWS_1252: [u16; 32] = [
    0x20AC, 0, 0x201A, 0x192, 0x201E, 0x2026, 0x2020, 0x2021, 0x2C6, 0x2030,
    0x160, 0x2039, 0x152, 0, 0x17D, 0, 0, 0x2018, 0x2019, 0x201C, 0x201D,
    0x2022, 0x2013, 0x2014, 0x2DC, 0x2122, 0x161, 0x203A, 0x153, 0, 0x17E,
    0x178,
];

fn single_byte(data: &[u8], high: &[u16]) -> Option<String> {
    // Where the bytes after the table continue.
    let next = if high.len() == 64 { 0x410 } else { 0xA0 };
    data.iter()
        .map(|&b| {
            let Some(i) = usize::from(b).checked_sub(0x80) else {
                return Some(char::from(b));
            };
            let code = match high.get(i) {
                Some(0) => return None,
                Some(code) => u32::from(*code),
                None => next + (i - high.len()) as u32,
            };
            char::from_u32(code)
        })
        .collect()
}

fn bytes(uri: &str, c: &Call<'_, '_, '_>) -> Result<Vec<u8>> {
    let bad = |m: String| Error::new(ErrorCode::Fout1170, m);
    if uri.contains('#') {
        return Err(bad(format!("fragment in text URI {uri}")));
    }
    if c.ctx.sandboxed {
        return Err(crate::xpath::eval::untrusted(uri));
    }
    let resolver = c
        .ctx
        .text
        .as_ref()
        .ok_or_else(|| bad(format!("no text resolver for {uri}")))?;
    let uri = match c.ctx.static_ctx.base_uri() {
        Some(base) => uri::resolve_ref(uri, Some(base))
            .map_err(|e| bad(e.to_string()))?,
        None => uri.into(),
    };
    resolver.bytes(&uri)
}

fn text(c: &Call<'_, '_, '_>) -> Result<Option<String>> {
    let mut map = XdmMap::new();
    match c.vals[1].first() {
        Some(Item::Map(m)) => map = XdmMap::clone(m),
        Some(item) => {
            map.insert(
                Atomic::string("encoding"),
                Sequence::one(item.clone()),
            );
        }
        None => {}
    }
    let o = native::options(&map, &TEXT, c.ctx)?;
    let Some(uri) = c.string(0) else { return Ok(None) };
    let encoding = o.string("encoding");
    if let Some(name) = &encoding {
        // A byte order mark of another encoding.
        if bytes(&uri, c).is_ok_and(|data| conflicts(&data, name)) {
            return Err(Error::new(
                ErrorCode::Fout1190,
                format!("the text is not in {name}"),
            ));
        }
    }
    let mut text = if o.boolean("fallback", false) {
        let data = bytes(&uri, c)?;
        let text = decode(&data, encoding.as_deref())
            .unwrap_or_else(|| String::from_utf8_lossy(&data).into_owned());
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
        text.replace(['\0', '\u{fffe}', '\u{ffff}'], "\u{fffd}")
    } else {
        let name = OwnedName::new(FN_NS, "unparsed-text");
        let mut args = vec![c.vals[0].clone()];
        args.extend(encoding.as_deref().map(native::text));
        let v = eval_engine_call(&name, &args, c.ctx, c.host)?;
        single_atomic(&v, c.ctx)?.to_xpath_string()
    };
    if o.boolean("normalize-newlines", false) {
        text = text.replace("\r\n", "\n").replace('\r', "\n");
    }
    Ok(Some(text))
}

/// Whether the bytes start with the mark of another encoding.
fn conflicts(data: &[u8], encoding: &str) -> bool {
    let marked = match data {
        [0xef, 0xbb, 0xbf, ..] => "utf-8",
        [0xfe, 0xff, ..] => "utf-16be",
        [0xff, 0xfe, ..] => "utf-16le",
        _ => return false,
    };
    let name = encoding.to_ascii_lowercase();
    let name = if name == "utf8" { "utf-8" } else { &name };
    name != marked && (name != "utf-16" || marked == "utf-8")
}

/// Whether a document type declaration refers to another resource.
#[cfg(feature = "xml")]
pub(crate) fn is_external(text: &str) -> bool {
    let Some((head, rest)) = text.split_once("<!DOCTYPE") else {
        return false;
    };
    // An element before it means that this is text or a comment.
    let element = |c: char| c.is_alphabetic() || c == '_';
    if head.split('<').skip(1).any(|s| s.starts_with(element)) {
        return false;
    }
    let end = rest.find(['[', '>']).unwrap_or(rest.len());
    let has = |s: &str| {
        s.split(['"', '\'']).step_by(2).any(|s| {
            s.split_ascii_whitespace().any(|w| w == "SYSTEM" || w == "PUBLIC")
        })
    };
    if has(&rest[..end]) {
        return true;
    }
    if !rest[end..].starts_with('[') {
        return false;
    }
    let subset = rest[end..].split("]>").next().unwrap_or_default();
    subset.split("<!ENTITY").skip(1).any(|s| {
        let s = s.split('>').next().unwrap_or_default();
        has(s) && !s.contains("NDATA")
    })
}

#[cfg(feature = "xml")]
fn document(
    text: &str,
    o: &Options,
    fragment: bool,
    url: Option<&str>,
    c: &Call<'_, '_, '_>,
) -> Result<Sequence> {
    let strip = strips(o)?;
    let trusted = o.boolean("trust-external", false);
    if trusted && c.ctx.sandboxed {
        return Err(untrusted("trust-external"));
    }
    if !trusted && !fragment && is_external(text) {
        return Err(Error::new(
            ErrorCode::Fodc0016,
            "the document refers to other resources",
        ));
    }
    let base = match (url, o.string("base-uri")) {
        (Some(url), _) => Some(url.to_string()),
        (None, Some(b)) => Some(
            uri::resolve_ref(&b, c.ctx.static_ctx.base_uri()).unwrap_or(b),
        ),
        _ => c.ctx.static_ctx.base_uri().map(ToString::to_string),
    };
    let validate = o.boolean("dtd-validation", false);
    let trusted = trusted && is_external(text);
    let dtd = if validate || trusted {
        let fetch = |uri: &str| decode(&bytes(uri, c).ok()?, None);
        if !trusted {
            // Below, exi reads only what `dtd::read` makes of this.
            nodefn::parse(text, c.ctx, false)?;
        }
        dtd::read(text, base.as_deref(), &fetch)?
    } else {
        None
    };
    if validate && dtd.is_none() {
        return Err(Error::new(
            ErrorCode::Fodc0007,
            "a document without a DTD cannot be validated",
        ));
    }
    let text = dtd.as_ref().map_or(text, |d| &d.text);
    let mut doc = nodefn::parse(text, c.ctx, fragment)?;
    if o.boolean("xinclude", false) {
        const XI: &str = "http://www.w3.org/2001/XInclude";
        let view = TreeView::new(&doc);
        let includes = view
            .descendants(doc.document_node())
            .into_iter()
            .any(|i| view.node_name(i).is_some_and(|n| n.uri() == XI));
        if includes {
            return Err(Error::new(
                ErrorCode::Fodc0013,
                "XInclude is not supported",
            ));
        }
    }
    let mut blank = match &dtd {
        Some(dtd) if validate => dtd.validate(&TreeView::new(&doc))?,
        _ => Vec::new(),
    };
    if strip {
        blank.clear();
        blanks(&TreeView::new(&doc), doc.document_node(), &mut blank);
    }
    for id in blank {
        doc.unlink(id);
    }
    let detached = match o.string("xsd-validation") {
        Some(v) if v != "skip" => {
            validate_doc(&mut doc, &v, o, base.as_deref(), c)?
        }
        _ => Default::default(),
    };
    let node = doc.document_node();
    if let Some(url) = url {
        doc.set_url(url);
        let id = c.ctx.docs.add_variant(doc, &variant(o, url)?, detached);
        return Ok(Node::dom(id, node).into());
    }
    let id = c.ctx.docs.store_detached(
        doc,
        fragment,
        base.as_deref(),
        detached,
    );
    Ok(Sequence::from(Node::dom(id, node)))
}

#[cfg(feature = "xml")]
fn validate_doc(
    doc: &mut Document<'_>,
    mode_str: &str,
    o: &Options,
    base: Option<&str>,
    c: &Call<'_, '_, '_>,
) -> Result<Detached> {
    use exi::validate::ValidationMode;
    const XSI: &str = "http://www.w3.org/2001/XMLSchema-instance";
    let invalid = |msg: String| Error::new(ErrorCode::Fodc0014, msg);
    let (mode, type_name) = if let Some(t) = mode_str.strip_prefix("type ") {
        let t = t.trim();
        let qn = if let Some(rest) = t.strip_prefix("Q{") {
            let (uri, local) = rest
                .split_once('}')
                .ok_or_else(|| invalid(format!("invalid type '{t}'")))?;
            OwnedName::new(uri, local)
        } else if let Some((pfx, local)) = t.split_once(':') {
            let uri = c
                .ctx
                .static_ctx
                .namespace_uri(pfx)
                .ok_or_else(|| invalid(format!("unbound prefix '{pfx}'")))?;
            OwnedName::new(uri, local)
        } else {
            OwnedName::new(c.ctx.static_ctx.default_element_namespace(), t)
        };
        (ValidationMode::Strict, Some(qn))
    } else if mode_str == "lax" {
        (ValidationMode::Lax, None)
    } else {
        (ValidationMode::Strict, None)
    };
    let Some(el) = doc.root() else {
        return Err(invalid("document has no element child".into()));
    };
    let mut schema = c.ctx.static_ctx.schema().cloned();
    if schema.is_none() && type_name.as_ref().is_some_and(|q| q.as_name().uri() == XS_NS) {
        if let Ok(builtin) = exi::grammar::GrammarSet::builtin_types() {
            schema = Some(alloc::sync::Arc::new(builtin));
        }
    }
    if o.boolean("use-xsi-schema-location", false) {
        let mut locs: Vec<String> = Vec::new();
        let view = TreeView::new(doc);
        for attr in doc.attributes(el) {
            let Some(q) = view.node_name(attr) else { continue };
            if q.uri() == XSI && q.local_name() == "schemaLocation" {
                let text = doc.content(attr);
                let parts: Vec<&str> = text.split_whitespace().collect();
                for pair in parts.chunks(2) {
                    if let Some(loc) = pair.get(1) {
                        locs.push((*loc).to_string());
                    }
                }
            } else if q.uri() == XSI
                && q.local_name() == "noNamespaceSchemaLocation"
            {
                for loc in doc.content(attr).split_whitespace() {
                    locs.push(loc.to_string());
                }
            }
        }
        if !locs.is_empty() {
            let mut compiler = exi::xsd::XsdCompiler::new();
            let mut loaded: Vec<(String, Vec<u8>)> = Vec::new();
            for loc in locs {
                let resolved = uri::resolve_ref(&loc, base).unwrap_or(loc);
                if let Ok(data) = bytes(&resolved, c) {
                    loaded.push((resolved, data));
                }
            }
            if !loaded.is_empty() {
                let mut roots = Vec::new();
                for (u, data) in &loaded {
                    compiler = compiler.document(u.as_str(), data);
                    roots.push(u.as_str());
                }
                if let Ok(compiled) = compiler.compile_documents(roots) {
                    schema = Some(alloc::sync::Arc::new(compiled));
                }
            }
        }
    }
    let Some(schema) = schema else {
        return if mode == ValidationMode::Lax {
            Ok(Detached::default())
        } else {
            Err(invalid("no schema available for validation".into()))
        };
    };
    let Some(strings) = c.ctx.docs.strings() else {
        return Err(Error::new(ErrorCode::Fodc0009, "no string table"));
    };
    let expected_type = type_name
        .as_ref()
        .and_then(|q| schema.type_id(q.as_name().uri(), q.as_name().local_name()));
    if type_name.is_some() && expected_type.is_none() {
        return Err(Error::new(
            ErrorCode::Fodc0008,
            "unknown validation type",
        ));
    }
    let grammars = schema
        .attach(strings)
        .map_err(|e| invalid(e.to_string()))?;
    let res = doc
        .validate_node(el, &grammars, mode, expected_type)
        .map_err(|e| invalid(e.to_string()))?;
    let mut types = BTreeMap::new();
    for (nid, tn) in res.element_types.into_iter().chain(res.attribute_types) {
        types.insert(nid, tn);
    }
    Ok(Detached { types, schema: Some(schema.clone()), ..Default::default() })
}

#[cfg(not(feature = "xml"))]
fn document(
    _: &str,
    _: &Options,
    _: bool,
    _: Option<&str>,
    _: &Call<'_, '_, '_>,
) -> Result<Sequence> {
    Err(Error::new(ErrorCode::Fodc0013, "no XML parser in this build"))
}

/// Finds text nodes of white space outside `xml:space="preserve"`.
#[cfg(feature = "xml")]
fn blanks(view: &TreeView<'_, '_>, id: NodeId, out: &mut Vec<NodeId>) {
    if view.kind(id) == Some(XdmNodeKind::Element)
        && deep_equal::space(view, id, false)
    {
        return;
    }
    for i in view.children(id) {
        if view.kind(i) == Some(XdmNodeKind::Text) {
            if view.string_value(i).chars().all(strings::is_space) {
                out.push(i);
            }
        } else {
            blanks(view, i, out);
        }
    }
}

const HTML: [(&str, &str); 2] =
    [("encoding", "xs:string?"), ("fail-on-error", "xs:boolean?")];

#[cfg(feature = "html")]
fn html(name: &str, c: &Call<'_, '_, '_>) -> Result<Sequence> {
    let bad = |m: String| Error::new(ErrorCode::Fodc0011, m);
    let o = c.options(1, &HTML)?;
    let encoding = o.string("encoding");
    let mut url = None;
    let text = if name == "html-doc" {
        let Some(uri) = c.string(0) else { return Ok(Sequence::empty()) };
        let missing =
            |e: Error| Error::new(ErrorCode::Fodc0002, e.to_string());
        let base = c.ctx.static_ctx.base_uri();
        let uri = uri::resolve_ref(&uri, base).map_err(missing)?;
        let data = bytes(&uri, c).map_err(missing)?;
        url = Some(uri);
        decode(&data, encoding.as_deref())
            .ok_or_else(|| bad("bytes that are not text".into()))?
    } else {
        match input(c, encoding.as_deref()).map_err(|e| bad(e.to_string()))? {
            Some(s) => s,
            None => return Ok(Sequence::empty()),
        }
    };
    let xhtml =
        exi::html::html_to_xhtml(&text).map_err(|e| bad(e.to_string()))?;
    if o.boolean("fail-on-error", false) {
        if let Some(e) = super::html::error(&text) {
            return Err(bad(e));
        }
    }
    let none = native::options(&XdmMap::new(), &[], c.ctx)?;
    document(&xhtml, &none, false, url.as_deref(), c)
}

#[cfg(not(feature = "html"))]
fn html(_: &str, c: &Call<'_, '_, '_>) -> Result<Sequence> {
    c.options(1, &HTML)?;
    if c.vals[0].is_empty() {
        return Ok(Sequence::empty());
    }
    Err(Error::new(ErrorCode::Fodc0011, "no HTML parser in this build"))
}

fn properties() -> Sequence {
    let mut map = XdmMap::new();
    let decimal = |s: &str| DecimalValue::parse(s).map(Atomic::Decimal).ok();
    let mut add = |name: &str, value: Option<Atomic>| {
        if let Some(value) = value {
            let name = Atomic::QName(OwnedName::new("", name));
            map.insert(name, value.into());
        }
    };
    add("xpath-version", decimal("4.0"));
    add("xsd-version", decimal("1.1"));
    add("product-name", Some(Atomic::string("exege")));
    add("product-version", Some(Atomic::string(env!("CARGO_PKG_VERSION"))));
    for (name, has) in [
        ("schema-aware", cfg!(feature = "xml")),
        ("accepts-typed-data", true),
        ("supports-xinclude", false),
        ("supports-dtd-validation", cfg!(feature = "xml")),
        ("supports-dtd-attribute-typing", cfg!(feature = "xml")),
        ("supports-invisible-xml", true),
        ("supports-dynamic-xquery", cfg!(feature = "xquery")),
        ("supports-dynamic-xslt", cfg!(feature = "xslt")),
        ("supports-binary-library", true),
        (
            "supports-file-library",
            cfg!(all(feature = "std", not(target_arch = "wasm32"))),
        ),
        ("supports-arithmetic-mode-decimal", false),
    ] {
        add(name, Some(Atomic::boolean(has)));
    }
    Sequence::one(Item::from(map))
}
