// F&O fn:transform (https://www.w3.org/TR/xpath-functions-31/#func-transform)
use super::*;
use crate::xslt::eval::{Output, Outputs, ResultValue};
use crate::xslt::{CompileOptions, Stylesheet, TransformOptions};

pub(crate) const MAX_DEPTH: usize = 4;

fn invalid(message: &'static str) -> Error {
    Error::new(ErrorCode::Foxt0002, message)
}

fn document<'a, 'g>(
    node: &Node,
    ctx: &'a DynamicContext<'_, 'g>,
) -> Result<&'a Document<'g>> {
    if let Node::Dom { doc, id } = node {
        let view = ctx.view(*doc)?;
        if *id == view.document_node()
            || (view.parent(*id) == Some(view.document_node())
                && view.kind(*id) == Some(XdmNodeKind::Element))
        {
            return Ok(view.document());
        }
    }
    Err(invalid("expected a document node"))
}

pub(super) fn call<'g>(
    options: &Sequence,
    ctx: &DynamicContext<'_, 'g>,
    host: Option<&dyn HostFunctions<'g>>,
) -> Result<Sequence> {
    // Each transformation starts a fresh XPath call stack.
    if ctx.transform_depth >= MAX_DEPTH {
        return Err(Error::new(
            ErrorCode::Foxt0004,
            "nested transformation limit exceeded",
        ));
    }
    let map = single_map(options)?;
    let get = |key: &str| map.get(&Atomic::string(key));
    let string = |key: &str| get(key).map(|v| string_arg(v, ctx)).transpose();
    let name = |key: &str| {
        get(key)
            .map(|v| match single_item(v)? {
                Item::Atomic(Atomic::QName(q)) => Ok(q.clone()),
                _ => Err(invalid("expected a QName")),
            })
            .transpose()
    };
    check_processor(map, ctx)?;
    let mut opts = TransformOptions::new()
        .with_max_sequence_len(ctx.max_sequence_len)
        .with_max_depth(ctx.max_call_depth)
        .with_atomization(ctx.atomization);
    opts.transform_depth = ctx.transform_depth + 1;
    let template = name("initial-template")?;
    let mode = name("initial-mode")?;
    let selection = get("initial-match-selection");
    let source = get("source-node");
    let place = match string("source-location")? {
        Some(_) if source.is_some() || selection.is_some() => {
            return Err(invalid("conflicting initial invocation options"));
        }
        Some(uri) => Some(Sequence::from(uri::doc(&uri, ctx)?)),
        None => None,
    };
    let source = source.or(place.as_ref());
    if (source.is_some() && selection.is_some())
        || (template.is_some() && (mode.is_some() || selection.is_some()))
    {
        return Err(invalid("conflicting initial invocation options"));
    }
    if let Some(f) = name("initial-function")? {
        if template.is_some() || mode.is_some() || selection.is_some() {
            return Err(invalid("conflicting initial function options"));
        }
        let args = single_array(
            get("function-params")
                .ok_or_else(|| invalid("missing function arguments"))?,
        )?;
        opts.initial_function = Some((f, args.members().to_vec()));
    }
    if get("package-name").is_some() {
        return Err(Error::new(
            ErrorCode::Foxt0001,
            "unsupported XSLT invocation",
        ));
    }
    if let Some(on) = get("enable-assertions") {
        opts = opts.with_assertions(on.effective_boolean_value()?);
    }
    let xsl = |q: &OwnedName, local: &str| {
        q.as_name().is(crate::xslt::XSL_NS, local)
    };
    if mode.as_ref().is_some_and(|m| xsl(m, "unnamed")) {
        opts = opts.with_unnamed_mode();
    } else if mode.as_ref().is_some_and(|m| xsl(m, "default")) {
    } else if let Some(m) = mode {
        opts = opts.with_mode(m);
    }
    if let Some(t) = template {
        opts = opts.with_initial_template(t);
    } else if source.or(selection).is_none() && opts.initial_function.is_none()
    {
        opts = opts.with_initial_template(OwnedName::new(
            "http://www.w3.org/1999/XSL/Transform",
            "initial-template",
        ));
    }
    let base = string("base-output-uri")?
        .map(|uri| uri::resolve_ref(&uri, ctx.static_ctx.base_uri()))
        .transpose()?;
    if let Some(uri) = &base {
        opts = opts.with_base_output_uri(uri);
    }
    let format = string("delivery-format")?;
    let raw = format.as_deref() == Some("raw");
    let serialized = match format.as_deref() {
        Some("serialized") => true,
        None | Some("document" | "raw") => false,
        _ => return Err(invalid("unsupported delivery format")),
    };
    // XPath 4.0: an untrusted stylesheet reads no other resources.
    let sandboxed;
    let trusted = ctx.trusts(map)?;
    let inner = if trusted {
        ctx
    } else {
        sandboxed = ctx.clone().sandbox();
        &sandboxed
    };
    let resolver = Modules(inner);
    let mut compile = CompileOptions::new()
        .with_resolver(&resolver)
        .with_max_nesting(ctx.static_ctx.max_nesting());
    for option in [
        "static-params",
        "stylesheet-params",
        "template-params",
        "tunnel-params",
    ] {
        let Some(params) = get(option) else {
            continue;
        };
        for (key, value) in single_map(params)?.entries() {
            let Atomic::QName(q) = key else {
                return Err(Error::new(
                    if ctx.static_ctx.xpath31 {
                        ErrorCode::Foxt0002
                    } else {
                        ErrorCode::Xpty0004
                    },
                    "expected QName parameter key",
                ));
            };
            // Node IDs belong to the caller's document set.
            if (!raw || option == "static-params")
                && !value.iter().all(|item| matches!(item, Item::Atomic(_)))
            {
                return Err(invalid("expected atomic stylesheet parameters"));
            }
            let pair = (q.clone(), value.clone());
            match option {
                "static-params" => {
                    compile.static_params.push(pair.clone());
                    opts = opts.with_param(pair.0, pair.1);
                }
                "template-params" => opts.template_params.push(pair),
                "tunnel-params" => opts.tunnel_params.push(pair),
                _ => opts = opts.with_param(pair.0, pair.1),
            }
        }
    }
    let node = match (
        get("stylesheet-node"),
        get("stylesheet-text"),
        get("stylesheet-location"),
    ) {
        (Some(n), None, None) => single_node(n)?.clone(),
        #[cfg(feature = "xml")]
        (None, Some(text), None) => {
            single_node(&nodefn::parse_xml(text, ctx, false)?)?.clone()
        }
        (None, None, Some(location)) => {
            uri::doc(&string_arg(location, ctx)?, ctx)?
        }
        _ => return Err(invalid("supply exactly one stylesheet")),
    };
    let Node::Dom { doc, id } = &node else {
        return Err(invalid("expected stylesheet node"));
    };
    let view = ctx.view(*doc)?;
    if view.kind(*id) == Some(XdmNodeKind::Element) {
        compile.root = Some(*id);
    } else if *id != view.document_node() {
        return Err(invalid("expected stylesheet document or element"));
    }
    let sheet_base = match string("stylesheet-base-uri")? {
        Some(base) => {
            Some(uri::resolve_ref(&base, ctx.static_ctx.base_uri())?)
        }
        None if get("stylesheet-text").is_some() => None,
        None => uri::base_uri(&view, *id),
    };
    if let Some(uri) = sheet_base {
        compile = compile.with_base_uri(&uri);
    }
    let sheet = Stylesheet::compile_with(view.document(), &compile)?;
    let output = run(
        &sheet,
        opts,
        source,
        selection,
        get("global-context-item"),
        inner,
        raw,
    )?;
    let mut result = XdmMap::new();
    let mut deliver = |uri: Option<&str>,
                       output: ResultValue<'g>|
     -> Result<()> {
        let ResultValue { value, output } = output;
        let mut value = match value {
            Output::Raw(value) => value,
            Output::Document(doc) => {
                let root = doc.document_node();
                let id = ctx.docs.store_created(doc, false, uri);
                Sequence::from(Node::dom(id, root))
            }
        };
        if serialized {
            value = Sequence::from(Atomic::string(&serialize_output(
                &value,
                &output,
                get("serialization-params"),
                ctx,
            )?));
        }
        if let Some(post) = get("post-process") {
            let key = uri
                .map(|u| Sequence::from(Atomic::any_uri(u)))
                .unwrap_or_else(Sequence::empty);
            value =
                eval_call_item(single_item(post)?, &[key, value], ctx, host)?;
        }
        let key = Atomic::string(uri.unwrap_or("output"));
        if result.get(&key).is_some() {
            return Err(Error::new(
                ErrorCode::Xtde1490,
                "duplicate result URI",
            ));
        }
        result.insert(key, value);
        Ok(())
    };
    let empty = match &output.primary.value {
        Output::Document(doc) => {
            doc.first_child(doc.document_node()).is_none()
        }
        Output::Raw(value) => match value.first() {
            Some(Item::Node(Node::Dom { doc, id })) if !raw => {
                ctx.view(*doc)?.children(*id).is_empty()
            }
            item => item.is_none(),
        },
    };
    if !empty || output.secondary.is_empty() {
        deliver(base.as_deref(), output.primary)?;
    }
    for (uri, doc) in output.secondary {
        let absolute = uri::resolve_ref(
            &uri,
            base.as_deref().or(ctx.static_ctx.base_uri()),
        )?;
        deliver(Some(&absolute), doc)?;
    }
    Ok(Sequence::from(Item::from(result)))
}

fn check_processor(map: &XdmMap, ctx: &DynamicContext<'_, '_>) -> Result<()> {
    let get = |key: &str| map.get(&Atomic::string(key));
    if let Some(props) = get("requested-properties") {
        for (key, value) in single_map(props)?.entries() {
            let Atomic::QName(q) = key else {
                return Err(invalid("expected property QName"));
            };
            let actual = crate::xslt::eval::SYSTEM_PROPERTIES
                .iter()
                .find(|(local, _)| q.as_name().is(crate::xslt::XSL_NS, local))
                .map(|(_, v)| *v);
            let expected = match single_atomic(value, ctx)? {
                Atomic::Boolean(true) => String::from("yes"),
                Atomic::Boolean(false) => String::from("no"),
                v => v.to_xpath_string(),
            };
            if actual != Some(expected.as_str()) {
                return Err(Error::new(
                    ErrorCode::Foxt0001,
                    "requested XSLT property unavailable",
                ));
            }
        }
    }
    if let Some(version) = get("xslt-version") {
        let version = single_atomic(version, ctx)?;
        if !matches!(version, Atomic::Decimal(_) | Atomic::Integer(_)) {
            return Err(Error::new(
                ErrorCode::Xpty0004,
                "xslt-version must be decimal",
            ));
        }
        if !matches!(version.to_xpath_string().as_str(), "1" | "2" | "3" | "4")
        {
            return Err(Error::new(
                ErrorCode::Foxt0001,
                "unsupported XSLT version",
            ));
        }
    }
    if get("initial-function").is_some() != get("function-params").is_some() {
        return Err(invalid("initial-function requires function-params"));
    }
    Ok(())
}

fn run<'g>(
    sheet: &Stylesheet,
    mut opts: TransformOptions,
    source: Option<&Sequence>,
    selection: Option<&Sequence>,
    global: Option<&Sequence>,
    ctx: &DynamicContext<'_, 'g>,
    raw: bool,
) -> Result<Outputs<'g>> {
    let empty;
    let selection = if let Some(seq) = selection {
        if raw || seq.iter().all(|i| matches!(i, Item::Atomic(_))) {
            opts.initial_items = Some(seq.clone());
            None
        } else {
            Some(seq)
        }
    } else {
        None
    };
    if !raw
        && opts.initial_function.as_ref().is_some_and(|(_, args)| {
            args.iter()
                .any(|v| v.iter().any(|i| !matches!(i, Item::Atomic(_))))
        })
    {
        return Err(invalid("expected atomic function arguments"));
    }
    let input = if let Some(s) = source.or(selection).or(global) {
        let Node::Dom { doc, id } = single_node(s)? else {
            return Err(invalid("expected source node"));
        };
        let view = ctx.view(*doc)?;
        opts.source_fragment = view.fragment;
        opts.source_id = *doc;
        if *id != view.document_node() && source.or(selection).is_some() {
            opts.selection = Some(*id);
        }
        if let Some(global) = global {
            let Node::Dom { doc: g, id } = single_node(global)? else {
                return Err(invalid("expected global node"));
            };
            if g != doc {
                return Err(invalid("global node must belong to source tree"));
            }
            if *id != view.document_node() {
                opts.global_node = Some(*id);
            }
        } else if source.is_none() {
            opts = opts.without_global_context();
        }
        view.document()
    } else {
        opts = opts.without_global_context();
        empty = Document::new(
            ctx.docs.strings().ok_or_else(|| invalid("no string pool"))?,
        );
        &empty
    };
    // Before 4.0, only the documents of the caller are there to read.
    let text = ctx.text_resolver().filter(|_| !ctx.static_ctx.xpath31);
    let caller = (&ctx.docs, text);
    sheet.run_within(input, &opts, None, false, Some(caller), Some(!raw))
}
struct Modules<'a, 'd, 'g>(&'a DynamicContext<'d, 'g>);

impl<'g> crate::xslt::ModuleResolver<'g> for Modules<'_, '_, 'g> {
    fn resolve<'a>(
        &'a self,
        href: &str,
        base: Option<&str>,
    ) -> Result<crate::xslt::ResolvedModule<'a, 'g>> {
        let location = uri::resolve_ref(href, base).map_err(|_| {
            Error::new(ErrorCode::Xtse0165, "cannot resolve stylesheet module")
        })?;
        let node = uri::doc(&location, self.0)?;
        let document = document(&node, self.0)?;
        Ok(crate::xslt::ResolvedModule {
            uri: document.url().ok_or_else(|| invalid("module has no URI"))?,
            document,
        })
    }
}
