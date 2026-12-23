// tests/xdm.rs
//
// Integration tests for exege::xdm over exi::dom::Document
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.

use core::cmp::Ordering;

use exi::dom::Document;
use exi::strings::{GlobalConfig, GlobalStrings};
use exi::{
    BinaryKind, DateTime, DateTimeKind, Decimal, Doctype, Float, OwnedName,
    OwnedValue, Value,
};

use exege::ErrorCode;
use exege::xdm::{
    Atomic, AtomicType, AtomizationMode, DecimalValue, DocId, DocSet,
    Duration, DurationKind, Integer, Item, Node, Sequence, TreeView, XdmArray,
    XdmFunction, XdmMap, XdmNodeKind, exi_float_to_f64, f64_to_exi_float,
};

fn pool() -> GlobalStrings {
    GlobalStrings::new(GlobalConfig::new()).expect("GlobalStrings")
}

#[test]
fn xml_namespaces_kinds_and_global_names() {
    let strings = pool();
    let xml = br#"<!DOCTYPE doc><doc xmlns="urn:default" xmlns:p="urn:outer" id="1"><!--c--><?pi data?><p:child xmlns:p="urn:inner"><plain xmlns=""/></p:child></doc>"#;
    let doc = Document::parse_xml(&strings, xml).unwrap();
    let view = TreeView::new(&doc);

    let doc_node = view.document_node();
    assert_eq!(view.kind(doc_node), Some(XdmNodeKind::Document));
    assert!(doc.doctype().is_some());

    // Doctype is not an XDM node and must be skipped.
    let doc_children = view.children(doc_node);
    assert_eq!(doc_children.len(), 1);
    let root = doc_children[0];
    assert_eq!(view.kind(root), Some(XdmNodeKind::Element));
    assert!(view.node_name(root).unwrap().is("urn:default", "doc"));

    // Integer name matching via GlobalName.
    let doc_g = view.lookup_name("urn:default", "doc").unwrap();
    assert_eq!(view.global_name(root), Some(doc_g));
    assert!(view.lookup_name("urn:default", "missing").is_none());

    // Comment, PI, and child element.
    let kids = view.children(root);
    assert_eq!(kids.len(), 3);
    assert_eq!(view.kind(kids[0]), Some(XdmNodeKind::Comment));
    assert_eq!(view.string_value(kids[0]), "c");
    assert_eq!(view.kind(kids[1]), Some(XdmNodeKind::ProcessingInstruction));
    assert!(view.node_name(kids[1]).unwrap().is("", "pi"));
    assert_eq!(view.string_value(kids[1]), "data");
    assert_eq!(view.kind(kids[2]), Some(XdmNodeKind::Element));

    let p_child = kids[2];
    assert!(view.node_name(p_child).unwrap().is("urn:inner", "child"));
    let p_nss = view.namespace_nodes(p_child);
    assert!(
        p_nss
            .iter()
            .any(|n| n.prefix() == Some("p") && n.uri() == "urn:inner")
    );
    assert!(
        p_nss.iter().any(|n| n.prefix().is_none() && n.uri() == "urn:default")
    );
    assert!(p_nss.iter().any(|n| n.prefix() == Some("xml")));

    // Undeclared default namespace `xmlns=""` must be omitted.
    let plain = view.children(p_child)[0];
    assert!(view.node_name(plain).unwrap().is("", "plain"));
    let plain_nss = view.namespace_nodes(plain);
    assert!(plain_nss.iter().all(|n| n.prefix().is_some()));
    assert!(
        plain_nss
            .iter()
            .any(|n| n.prefix() == Some("p") && n.uri() == "urn:inner")
    );
}

#[test]
fn unmerged_adjacent_and_empty_text_nodes() {
    let strings = pool();
    let mut doc = Document::new(&strings);
    let root = doc.new_element("root").unwrap();
    doc.set_root(root).unwrap();

    let e0 = doc.new_text("");
    let t1 = doc.new_text("a");
    let e1 = doc.new_text("");
    let t2 = doc.new_text("b");
    let sep = doc.new_element("sep").unwrap();
    let e_only1 = doc.new_text("");
    let e_only2 = doc.new_text("");
    let tail = doc.new_element("tail").unwrap();

    for n in [e0, t1, e1, t2, sep, e_only1, e_only2, tail] {
        doc.append_child(root, n).unwrap();
    }

    let view = TreeView::new(&doc);
    assert_eq!(view.children(root), [t1, sep, tail]);
    assert_eq!(view.descendants(root), [t1, sep, tail]);
    assert_eq!(view.canonical_text(e0), Some(t1));
    assert_eq!(view.canonical_text(t1), Some(t1));
    assert_eq!(view.canonical_text(e1), Some(t1));
    assert_eq!(view.canonical_text(t2), Some(t1));
    assert_eq!(view.canonical_text(e_only1), None);
    assert_eq!(view.canonical_text(sep), None);

    assert_eq!(view.string_value(e0), "ab");
    assert_eq!(view.string_value(t1), "ab");
    assert_eq!(view.string_value(t2), "ab");
    assert_eq!(view.string_value(root), "ab");

    assert_eq!(view.following_siblings(t2), [sep, tail]);
    assert_eq!(view.preceding_siblings(tail), [t1, sep]);
    assert!(view.exi_value(t1).is_none());
}

#[test]
fn typed_exi_values_round_trip_and_atomization_modes() {
    let strings = pool();
    let mut doc = Document::new(&strings);
    let root = doc.new_element("rec").unwrap();
    doc.set_root(root).unwrap();

    let dt = DateTime {
        kind: DateTimeKind::DateTime,
        year: 2026,
        month: 12,
        day: 19,
        hour: 12,
        minute: 30,
        second: 0,
        fraction: None,
        tz_minutes: Some(0),
    };
    let qn = OwnedName::new("urn:ex", "tag").with_prefix("ex");
    let cases: [(&str, OwnedValue, AtomicType); 11] = [
        ("i", OwnedValue::Int(42), AtomicType::Integer),
        (
            "bi",
            OwnedValue::BigInt("123456789012345678901234567890".into()),
            AtomicType::Integer,
        ),
        (
            "d",
            OwnedValue::Decimal(Decimal::new(true, 12, 50, 2)),
            AtomicType::Decimal,
        ),
        (
            "bd",
            OwnedValue::BigDecimal("99999999999999999999999.250".into()),
            AtomicType::Decimal,
        ),
        (
            "f",
            OwnedValue::Float(Float { mantissa: 125, exponent: -2 }),
            AtomicType::Double,
        ),
        ("b", OwnedValue::Bool(true), AtomicType::Boolean),
        ("bdig", OwnedValue::BoolDigit(false), AtomicType::Boolean),
        (
            "b64",
            OwnedValue::Binary(vec![0x68, 0x69].into(), BinaryKind::Base64),
            AtomicType::Base64Binary,
        ),
        (
            "hex",
            OwnedValue::Binary(vec![0x0a, 0xff].into(), BinaryKind::Hex),
            AtomicType::HexBinary,
        ),
        ("dt", OwnedValue::DateTime(dt), AtomicType::DateTime),
        ("qn", OwnedValue::QName(qn), AtomicType::QName),
    ];

    for (name, val, expected_ty) in cases {
        let attr = doc.set_attribute_value(root, name, val.clone()).unwrap();
        let view = TreeView::new(&doc);

        let untyped = view.atomize(attr, AtomizationMode::Untyped).unwrap();
        assert_eq!(untyped.len(), 1);
        assert_eq!(untyped[0].atomic_type(), AtomicType::UntypedAtomic);

        let typed = view.atomize(attr, AtomizationMode::Typed).unwrap();
        assert_eq!(typed.len(), 1);
        assert_eq!(typed[0].atomic_type(), expected_ty);

        let round = Atomic::from_exi(val.as_value()).unwrap();
        let exi_back = round[0].to_exi();
        let again = Atomic::from_exi(exi_back.as_value()).unwrap();
        assert_eq!(again, round);
    }

    // Enum values atomize to xs:string in Typed mode.
    let en = doc
        .set_attribute_value(
            root,
            "mode",
            OwnedValue::Enum { ordinal: 1, text: "fast".into() },
        )
        .unwrap();
    // List values flatten in Typed mode.
    let list_el = doc.new_element("nums").unwrap();
    let list_txt = doc.new_value(OwnedValue::List(vec![
        OwnedValue::Int(10),
        OwnedValue::Int(20),
    ]));
    doc.append_child(list_el, list_txt).unwrap();
    doc.append_child(root, list_el).unwrap();

    let view = TreeView::new(&doc);
    assert_eq!(
        view.atomize(en, AtomizationMode::Typed).unwrap(),
        [Atomic::string("fast")]
    );
    assert_eq!(
        view.atomize(list_el, AtomizationMode::Typed).unwrap(),
        [Atomic::integer(10), Atomic::integer(20)]
    );

    // Zero-parse fast_f64 over numeric exi::Values.
    assert_eq!(
        view.fast_f64(doc.attribute_node(root, "i").unwrap()).unwrap(),
        42.0
    );
    assert_eq!(
        view.fast_f64(doc.attribute_node(root, "d").unwrap()).unwrap(),
        -12.5
    );
    assert_eq!(
        view.fast_f64(doc.attribute_node(root, "f").unwrap()).unwrap(),
        1.25
    );

    // DateTime string form and comment/PI/namespace atomization.
    let dt_attr = doc.attribute_node(root, "dt").unwrap();
    assert_eq!(
        view.atomize(dt_attr, AtomizationMode::Typed).unwrap()[0]
            .to_xpath_string(),
        "2026-12-19T12:30:00Z"
    );
    let comment = doc.new_comment("note");
    doc.append_child(root, comment).unwrap();
    let view = TreeView::new(&doc);
    assert_eq!(
        view.atomize(comment, AtomizationMode::Untyped).unwrap(),
        [Atomic::string("note")]
    );
    assert!(matches!(
        Atomic::from_exi(Value::Str("raw")).unwrap()[0],
        Atomic::String(_)
    ));
}

#[test]
fn document_order_including_detached_and_multiple_docs() {
    let strings = pool();
    let mut d1 = Document::new(&strings);
    d1.set_doctype(Doctype {
        name: "root",
        public_id: "",
        system_id: "",
        text: "",
    });
    let root = d1.new_element("root").unwrap();
    d1.set_root(root).unwrap();
    let a1 = d1.set_attribute(root, "a1", "1").unwrap();
    let a2 = d1.set_attribute(root, "a2", "2").unwrap();
    let c1 = d1.new_child(root, "c1", Some("x")).unwrap();
    let c2 = d1.new_child(root, "c2", Some("y")).unwrap();
    let detached1 = d1.new_element("d1").unwrap();
    let detached2 = d1.new_element("d2").unwrap();

    let mut d2 = Document::new(&strings);
    let r2 = d2.new_element("other").unwrap();
    d2.set_root(r2).unwrap();

    let mut docs = DocSet::new();
    let id1 = docs.add(&d1);
    let id2 = docs.add(&d2);
    let v1 = docs.get(id1).unwrap();

    assert_eq!(v1.compare_order(v1.document_node(), root), Ordering::Less);
    assert_eq!(v1.compare_order(root, a1), Ordering::Less);
    assert_eq!(v1.compare_order(a1, a2), Ordering::Less);
    assert_eq!(v1.compare_order(a2, c1), Ordering::Less);
    assert_eq!(v1.compare_order(c1, c2), Ordering::Less);
    assert_eq!(v1.compare_order(c2, c1), Ordering::Greater);

    // Detached nodes must not panic and must form a consistent order.
    let ord = v1.compare_order(detached1, detached2);
    assert_ne!(ord, Ordering::Equal);
    assert_eq!(v1.compare_order(detached2, detached1), ord.reverse());

    let ns_a = Node::namespace(id1, root, Some("a"), "urn:a");
    let ns_b = Node::namespace(id1, root, Some("b"), "urn:b");
    assert_eq!(v1.compare_nodes(&Node::dom(id1, root), &ns_a), Ordering::Less);
    assert_eq!(v1.compare_nodes(&ns_a, &ns_b), Ordering::Less);
    assert_eq!(v1.compare_nodes(&ns_b, &Node::dom(id1, a1)), Ordering::Less);
    assert_eq!(v1.compare_nodes(&ns_b, &Node::dom(id1, c1)), Ordering::Less);

    assert_eq!(
        docs.compare_nodes(&Node::dom(id1, c2), &Node::dom(id2, r2)),
        Some(Ordering::Less)
    );
}

#[test]
fn sequences_maps_arrays_and_ebv() {
    let docs = DocSet::new();
    assert!(!Sequence::empty().effective_boolean_value().unwrap());
    assert!(
        Sequence::from(Atomic::untyped("0"))
            .effective_boolean_value()
            .unwrap()
    );
    assert!(
        !Sequence::from(Atomic::integer(0)).effective_boolean_value().unwrap()
    );

    let strings = pool();
    let mut doc = Document::new(&strings);
    let root = doc.new_element("r").unwrap();
    doc.set_root(root).unwrap();
    let node_first = Sequence::from_items([
        Node::dom(DocId(0), root).into(),
        Atomic::integer(0).into(),
    ]);
    assert!(node_first.effective_boolean_value().unwrap());

    let multi_atomic = Sequence::from_items([
        Atomic::integer(1).into(),
        Atomic::integer(2).into(),
    ]);
    assert_eq!(
        multi_atomic.effective_boolean_value().unwrap_err().code(),
        ErrorCode::Forg0006
    );

    let mut m = XdmMap::new();
    m.insert(Atomic::integer(3), Sequence::from(Atomic::string("int")));
    m.insert(Atomic::double(3.0), Sequence::from(Atomic::string("double")));
    assert_eq!(m.len(), 1);
    assert_eq!(
        m.get(&Atomic::decimal(Decimal::new(false, 3, 0, 0)).unwrap())
            .unwrap()
            .first()
            .unwrap()
            .as_atomic(),
        Some(&Atomic::string("double"))
    );
    m.insert(Atomic::double(f64::NAN), Sequence::from(Atomic::string("nan")));
    assert!(m.contains_key(&Atomic::float(f32::NAN)));
    m.insert(Atomic::double(-0.0), Sequence::from(Atomic::string("zero")));
    assert!(m.contains_key(&Atomic::integer(0)));
    m.insert(Atomic::any_uri("u"), Sequence::from(Atomic::string("uri")));
    assert!(m.contains_key(&Atomic::untyped("u")));

    assert_eq!(
        docs.atomize_item(&Item::from(m), AtomizationMode::Untyped)
            .unwrap_err()
            .code(),
        ErrorCode::Foty0013
    );

    let arr = XdmArray::from_members(vec![
        Sequence::from(Atomic::integer(1)),
        Sequence::from(Item::from(XdmArray::from_members(vec![
            Sequence::from(Atomic::integer(2)),
            Sequence::empty(),
        ]))),
    ]);
    assert_eq!(arr.get(0).unwrap().len(), 1);
    assert_eq!(arr.flatten().len(), 2);
    assert_eq!(
        docs.atomize_sequence(
            &Sequence::from(Item::from(arr)),
            AtomizationMode::Untyped
        )
        .unwrap(),
        [Atomic::integer(1), Atomic::integer(2)]
    );
}

#[test]
fn numeric_and_duration_formatting() {
    assert_eq!(Integer::parse("-000").unwrap(), Integer::Small(0));
    assert_eq!(DecimalValue::parse("10.00").unwrap().to_xpath_string(), "10");
    assert_eq!(DecimalValue::parse("-0.00").unwrap().to_xpath_string(), "0");
    assert_eq!(
        Duration::new(DurationKind::YearMonth, false, 25, 0, None)
            .unwrap()
            .to_xpath_string(),
        "P2Y1M"
    );
    assert_eq!(
        Duration::new(DurationKind::Duration, false, 13, 3661, Some((50, 2)))
            .unwrap()
            .to_xpath_string(),
        "P1Y1MT1H1M1.5S"
    );
    assert_eq!(exi_float_to_f64(f64_to_exi_float(3.25e-8)), 3.25e-8);
    assert_eq!(Atomic::double(-0.0).to_xpath_string(), "-0");
    assert_eq!(Atomic::double(999_999.0).to_xpath_string(), "999999");
    assert_eq!(Atomic::double(1_000_000.0).to_xpath_string(), "1.0E6");
}

#[test]
fn function_items_and_owned_docs() {
    let f = XdmFunction::new(Some(exi::OwnedName::new("", "inc")), 1, 99u32);
    assert_eq!(f.arity(), 1);
    assert!(f.name().unwrap().as_name().is("", "inc"));
    assert_eq!(f.downcast_ref::<u32>(), Some(&99));
    assert!(f.downcast_ref::<i32>().is_none());
    assert_eq!(f.clone(), f);
    let other = XdmFunction::new(None, 1, 99u32);
    assert_ne!(f, other);

    let item: Item = f.into();
    assert!(item.as_function().is_some());
    assert_eq!(
        Sequence::one(item.clone())
            .effective_boolean_value()
            .unwrap_err()
            .code(),
        ErrorCode::Forg0006
    );
    let docs = DocSet::new();
    assert_eq!(
        docs.atomize_item(&item, AtomizationMode::Untyped).unwrap_err().code(),
        ErrorCode::Foty0013
    );

    let strings = pool();
    let mut owned = Document::new(&strings);
    let root = owned.new_element("tmp").unwrap();
    owned.set_root(root).unwrap();
    let mut set = DocSet::new();
    let id = set.add_owned(owned);
    assert!(set.get_doc(id).is_some());
    assert_eq!(set.get_doc(id).unwrap().root(), Some(root));
    assert!(set.get_doc(DocId(99)).is_none());
}

#[test]
fn sequence_clones_share_until_written() {
    let item = |n| Item::from(Atomic::integer(n));
    let original = Sequence::from_items([item(1), item(2)]);
    let mut copy = original.clone();
    assert!(core::ptr::eq(original.get(0).unwrap(), copy.get(0).unwrap()));
    copy.push(item(3));
    assert_eq!(copy, Sequence::from_items([item(1), item(2), item(3)]));
    assert_eq!(original.len(), 2);

    let twice = original.clone().concat(original.clone());
    assert_eq!(
        twice,
        Sequence::from_items([item(1), item(2), item(1), item(2)])
    );
    let prefixed = Sequence::one(item(0)).concat(original.clone());
    assert_eq!(prefixed, Sequence::from_items([item(0), item(1), item(2)]));
    assert!(original.clone().into_iter().eq([item(1), item(2)]));
    assert!(original.into_iter().eq([item(1), item(2)]));
}

#[test]
fn lexical_buffers_cover_binary_boundaries_and_unicode_names() {
    for len in [0, 1, 2, 3, 31, 32, 33, 47, 48, 49, 4097] {
        let bytes = vec![0xab; len];
        for (kind, atom) in [
            (BinaryKind::Hex, Atomic::HexBinary(bytes.clone().into())),
            (BinaryKind::Base64, Atomic::Base64Binary(bytes.clone().into())),
        ] {
            let mut buf = vec![0; len * 2 + 4];
            assert_eq!(
                atom.to_xpath_string(),
                Value::Binary(&bytes, kind).write_lexical(&mut buf).unwrap()
            );
        }
    }
    let local = "名".repeat(80);
    let name = OwnedName::new("urn:test", &local).with_prefix("π");
    assert_eq!(Atomic::qname(name).to_xpath_string(), format!("π:{local}"));
}

#[test]
fn maps_share_entries_and_keep_their_order() {
    let value = |n: u64| Sequence::from(Atomic::integer(n as i64));
    let check = |map: &XdmMap, list: &[(String, u64)]| {
        assert_eq!(map.len(), list.len());
        assert_eq!(map.entries().len(), list.len());
        let mut entries = map.entries();
        for (key, n) in list {
            let (k, v) = entries.next().unwrap();
            assert_eq!((k.to_xpath_string(), v), (key.clone(), &value(*n)));
            assert_eq!(map.get(&Atomic::untyped(key)), Some(v));
        }
        assert!(entries.next().is_none());
    };
    let mut seed = 7_u64;
    let mut random = move |n: u64| {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        (seed >> 33) % n
    };
    // Few keys change often, and many keys make deep trees.
    for keys in [6, 12, 60, 900] {
        let mut map = XdmMap::new();
        let mut list: Vec<(String, u64)> = Vec::new();
        let mut kept = Vec::new();
        for step in 0..4000 {
            // It grows for a while, then shrinks.
            let removes = if step % 2000 < 1200 { 2 } else { 8 };
            let key = random(keys).to_string();
            let at = list.iter().position(|(k, _)| *k == key);
            if random(10) < removes {
                let old = at.map(|at| value(list.remove(at).1));
                assert_eq!(map.remove(&Atomic::string(&key)), old);
            } else {
                match at {
                    Some(at) => list[at].1 = step,
                    None => list.push((key.clone(), step)),
                }
                let key = Atomic::string(&key);
                if step % 2 == 0 {
                    map.insert(key, value(step));
                } else {
                    map = map.put(key, value(step));
                }
            }
            if step % 250 == 0 {
                check(&map, &list);
                kept.push((map.clone(), list.clone()));
            }
        }
        // Later changes did not reach the copies.
        for (map, list) in &kept {
            check(map, list);
        }
    }
}

#[test]
fn maps_hold_keys_that_hash_alike() {
    // Every date has the same hash.
    let date = |n: u32| {
        let text = format!("20{:02}-01-{:02}", n / 28, n % 28 + 1);
        Atomic::DateTime(
            exege::xdm::parse_date_time(DateTimeKind::Date, &text).unwrap(),
        )
    };
    let mut map = XdmMap::new();
    for n in 0..100 {
        map.insert(date(n), Sequence::from(Atomic::integer(n.into())));
    }
    for n in 0..100 {
        let want = Sequence::from(Atomic::integer(n.into()));
        assert_eq!(map.remove(&date(n)), Some(want));
        assert!(!map.contains_key(&date(n)));
    }
    assert!(map.is_empty());
}
