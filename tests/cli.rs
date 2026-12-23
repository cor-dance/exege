// tests/cli.rs
//
// Command-line tests
// Copyright © 2026 Arc Riley
//
// This file is free software and available for distribution by
// the terms of the Apache 2.0 or MIT licenses. Code contributions
// are welcome only if this notice remains unchanged clearly
// communicating that changes are made under these same conditions.
//
//! The `exege` command, run as a user would.
#![cfg(feature = "cli")]

use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

/// A directory of its own for each test, which is where it runs.
struct Dir(PathBuf);

impl Dir {
    fn new(test: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(test);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Dir(dir)
    }

    fn put(&self, name: &str, bytes: impl AsRef<[u8]>) -> &Self {
        fs::write(self.0.join(name), bytes).unwrap();
        self
    }

    fn get(&self, name: &str) -> String {
        fs::read_to_string(self.0.join(name)).unwrap()
    }

    fn run(&self, args: &[&str], stdin: &[u8]) -> Output {
        let mut c = Command::new(env!("CARGO_BIN_EXE_exege"))
            .args(args)
            .current_dir(&self.0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // A command that fails may exit before reading its input.
        let _ = c.stdin.take().unwrap().write_all(stdin);
        c.wait_with_output().unwrap()
    }

    fn bytes(&self, args: &[&str]) -> Vec<u8> {
        let o = self.run(args, b"");
        let e = String::from_utf8_lossy(&o.stderr);
        assert!(o.status.success(), "exege {args:?}: {e}");
        o.stdout
    }

    fn ok(&self, args: &[&str]) -> String {
        String::from_utf8(self.bytes(args)).unwrap()
    }

    fn err(&self, args: &[&str]) -> String {
        let o = self.run(args, b"");
        assert_eq!(o.status.code(), Some(1), "exege {args:?}");
        assert!(o.stdout.is_empty());
        String::from_utf8(o.stderr).unwrap()
    }
}

/// A stylesheet with these declarations.
fn sheet(body: &str) -> String {
    format!(
        r#"<xsl:stylesheet version="3.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform" xmlns:xs="http://www.w3.org/2001/XMLSchema" exclude-result-prefixes="xs"><xsl:output omit-xml-declaration="yes"/>{body}</xsl:stylesheet>"#
    )
}

#[test]
fn xpath_prints_items_one_to_a_line() {
    let d = Dir::new("xpath");
    d.put("a.xml", "<r><i n='1'>x</i><i>y</i></r>");
    assert_eq!(d.ok(&["xpath", "1 to 3"]), "1\n2\n3\n");
    assert_eq!(d.ok(&["xpath", "//i/string()", "a.xml"]), "x\ny\n");
    assert_eq!(d.ok(&["xpath", "//i[1]", "a.xml"]), "<i n=\"1\">x</i>\n");
    assert_eq!(d.ok(&["xpath", "//@n", "a.xml"]), "n=\"1\"\n");
    assert_eq!(
        d.ok(&["xpath", "-m", "json", "map { 'a': [1, 2] }"]),
        "{\"a\":[1,2]}\n"
    );
    // Each file in turn.
    assert_eq!(d.ok(&["xpath", "count(//i)", "a.xml", "a.xml"]), "2\n2\n");
}

#[test]
fn xpath_binds_prefixes() {
    let d = Dir::new("prefixes");
    d.put("a.xml", "<p:r xmlns:p='urn:p' xmlns='urn:d'><i>x</i></p:r>");
    assert_eq!(d.ok(&["xpath", "name(/p:r)", "a.xml"]), "p:r\n");
    for args in [["-n", "d=urn:d", "//d:i"], ["-n", "=urn:d", "//i"]] {
        let expr = format!("{}/string()", args[2]);
        assert_eq!(d.ok(&["xpath", args[0], args[1], &expr, "a.xml"]), "x\n");
    }
}

#[test]
fn parameters_are_text_or_expressions() {
    let d = Dir::new("params");
    let args = ["xpath", "-p", "a=1+1", "-x", "b=1+1", "($a, $b)"];
    assert_eq!(d.ok(&args), "1+1\n2\n");
    d.put(
        "a.xsl",
        sheet(
            "<xsl:param name='n' as='xs:integer'/><xsl:template \
             name='xsl:initial-template'><o><xsl:value-of \
             select='$n + 1'/></o></xsl:template>",
        ),
    );
    assert_eq!(d.ok(&["xslt", "--param=n=41", "a.xsl"]), "<o>42</o>\n");
    d.put("a.xq", "declare variable $n external; $n * 2");
    assert_eq!(d.ok(&["xquery", "-x", "n=4", "a.xq"]), "8\n");
}

#[test]
fn input_comes_from_standard_input() {
    let d = Dir::new("stdin");
    let o = d.run(&["xpath", "string(/a)", "-"], b"<a>hi</a>");
    assert_eq!(o.stdout, b"hi\n");
    let o = d.run(&["xquery", "-"], b"1 + 1");
    assert_eq!(o.stdout, b"2\n");
}

#[test]
fn input_may_be_exi() {
    use exi::dom::Document;
    use exi::grammar::GrammarSet;
    use exi::strings::{GlobalConfig, GlobalStrings};
    use exi::{Header, Options, Writer, WriterConfig};
    let d = Dir::new("exi");
    let strings = GlobalStrings::new(GlobalConfig::new()).unwrap();
    let doc = Document::parse_xml(&strings, b"<a><b>hi</b></a>").unwrap();
    let grammars = GrammarSet::schemaless();
    let grammars = grammars.attach(&strings).unwrap();
    let config = WriterConfig::new(Options::default(), &grammars)
        .header(Header::WithOptions { cookie: true });
    let mut w = Writer::new(Vec::new(), config).unwrap();
    doc.write(&mut w).unwrap();
    d.put("a.exi", w.into_sink());
    assert_eq!(d.ok(&["xpath", "string(//b)", "a.exi"]), "hi\n");
    assert_eq!(d.ok(&["xpath", "doc('a.exi')//b/text()"]), "hi\n");
}

#[test]
fn xslt_reads_modules_and_documents_beside_it() {
    let d = Dir::new("modules");
    fs::create_dir(d.0.join("s")).unwrap();
    d.put("a.xml", "<a>in</a>");
    d.put("s/b.xml", "<b>beside</b>");
    d.put("s/a.xsl", sheet("<xsl:include href='b.xsl'/>"));
    d.put(
        "s/b.xsl",
        sheet(
            "<xsl:template match='/'><o><xsl:value-of select=\"a, \
             doc('b.xml')/b\"/></o></xsl:template>",
        ),
    );
    assert_eq!(d.ok(&["xslt", "s/a.xsl", "a.xml"]), "<o>in beside</o>\n");
    d.ok(&["xslt", "-o", "out.xml", "s/a.xsl", "a.xml"]);
    assert_eq!(d.get("out.xml"), "<o>in beside</o>");
}

#[test]
fn xquery_reads_modules() {
    let d = Dir::new("xquery");
    d.put(
        "m.xqm",
        "module namespace m = 'urn:m'; declare function m:f($x) { $x * 2 };",
    );
    d.put(
        "a.xq",
        "import module namespace m = 'urn:m' at 'm.xqm'; <r>{m:f(21)}</r>",
    );
    assert!(d.ok(&["xquery", "a.xq"]).ends_with("<r>42</r>\n"));
}

#[test]
fn nothing_comes_from_the_network() {
    let d = Dir::new("network");
    for expr in [
        "doc('http://example.org/a.xml')",
        "unparsed-text('https://example.org/a')",
    ] {
        let e = d.err(&["xpath", expr]);
        assert!(e.contains("only local files are read"), "{e}");
    }
}

#[test]
fn result_documents_stay_in_the_output_directory() {
    let d = Dir::new("results");
    let style = sheet(
        "<xsl:param name='to'/><xsl:template \
         name='xsl:initial-template'><xsl:result-document \
         href='{$to}'><o/></xsl:result-document></xsl:template>",
    );
    d.put("a.xsl", style);
    d.ok(&["xslt", "-d", "out", "-p", "to=x/y.xml", "a.xsl"]);
    assert_eq!(d.get("out/x/y.xml"), "<o/>");
    for to in ["../y.xml", "x/../../y.xml", "%2e%2e/y.xml"] {
        let to = format!("to={to}");
        let e = d.err(&["xslt", "-d", "out", "-p", &to, "a.xsl"]);
        assert!(e.contains("outside the output directory"), "{e}");
    }
    assert!(!d.0.join("y.xml").exists());
}

#[test]
fn result_document_without_href_is_the_main_result() {
    let d = Dir::new("no-href");
    let style = sheet(
        "<xsl:template name='xsl:initial-template'>\
         <xsl:result-document><o/></xsl:result-document></xsl:template>",
    );
    d.put("a.xsl", style);
    assert_eq!(d.ok(&["xslt", "a.xsl"]), "<o/>\n");
    d.ok(&["xslt", "-o", "out.xml", "a.xsl"]);
    assert_eq!(d.get("out.xml"), "<o/>");
}

#[cfg(unix)]
#[test]
fn result_documents_do_not_follow_links_out() {
    let d = Dir::new("links");
    d.put(
        "a.xsl",
        sheet(
            "<xsl:template name='xsl:initial-template'>\
             <xsl:result-document href='l/y.xml'><o/>\
             </xsl:result-document></xsl:template>",
        ),
    );
    fs::create_dir_all(d.0.join("out")).unwrap();
    fs::create_dir_all(d.0.join("else")).unwrap();
    std::os::unix::fs::symlink("../else", d.0.join("out/l")).unwrap();
    let e = d.err(&["xslt", "-d", "out", "a.xsl"]);
    assert!(e.contains("outside the output directory"), "{e}");
    assert!(!d.0.join("else/y.xml").exists());
}

#[test]
fn text_may_be_in_other_encodings() {
    let d = Dir::new("encodings");
    d.put("a.xml", b"<?xml version='1.0' encoding='ISO-8859-1'?><a>\xE9</a>");
    assert_eq!(d.ok(&["xpath", "string(/a)", "a.xml"]), "é\n");
    d.put(
        "a.xsl",
        r#"<xsl:stylesheet version="3.0" xmlns:xsl="http://www.w3.org/1999/XSL/Transform"><xsl:output method="xml" encoding="ISO-8859-1" omit-xml-declaration="yes"/><xsl:template match="a"><o><xsl:value-of select="."/>→</o></xsl:template></xsl:stylesheet>"#,
    );
    let out = d.bytes(&["xslt", "a.xsl", "a.xml"]);
    assert!(out.starts_with(b"<o>\xE9&#"), "{out:?}");
}

#[test]
fn entity_files_beside_a_document_are_read() {
    let d = Dir::new("entities");
    d.put("e.ent", "<!ENTITY hi 'hello'>");
    d.put(
        "a.xml",
        "<!DOCTYPE a [<!ENTITY % e SYSTEM 'e.ent'> %e;]><a>&hi;</a>",
    );
    assert_eq!(d.ok(&["xpath", "string(/a)", "a.xml"]), "hello\n");
    // An external DTD is not read, and no text goes missing silently.
    d.put("b.xml", "<!DOCTYPE a SYSTEM 'b.dtd'><a>1&rarr;2</a>");
    d.put("b.dtd", "<!ENTITY rarr '&#x2192;'>");
    let e = d.err(&["xpath", "string(/a)", "b.xml"]);
    assert!(e.contains("&rarr;"), "{e}");
    let e = d.err(&["xpath", "string(doc('b.xml'))"]);
    assert!(e.contains("&rarr;"), "{e}");
}

#[test]
fn endless_recursion_is_an_error() {
    // Frames are several times larger without optimization, so these
    // do not go to the default depth.
    let d = Dir::new("depth");
    d.put(
        "a.xq",
        "declare function local:f($n) { 1 + local:f($n + 1) }; local:f(0)",
    );
    let e = d.err(&["xquery", "--max-depth", "1000", "a.xq"]);
    assert!(e.contains("depth"), "{e}");
    d.put(
        "a.xsl",
        sheet(
            "<xsl:template name='xsl:initial-template'><a><xsl:for-each \
             select='1'><xsl:call-template name='xsl:initial-template'/>\
             </xsl:for-each></a></xsl:template>",
        ),
    );
    let e = d.err(&["xslt", "--max-depth", "1000", "a.xsl"]);
    assert!(e.contains("depth"), "{e}");
}

#[test]
fn deep_recursion_works() {
    let d = Dir::new("deep");
    d.put("a.xq", "declare function local:f($n) { if ($n = 0) then 0 else 1 + local:f($n - 1) }; local:f(2500)");
    assert_eq!(d.ok(&["xquery", "a.xq"]), "2500\n");
}

#[test]
fn errors_name_the_file_and_the_problem() {
    let d = Dir::new("errors");
    d.put("a.xsl", sheet("<xsl:template match='/'><xsl:value-of select='1 +'/></xsl:template>"));
    for (args, text) in [
        (&["xslt", "a.xsl"][..], "a.xsl"),
        (&["xslt", "none.xsl"], "none.xsl"),
        (&["xpath", "1 +"], "XPST0003"),
        (&["xpath", "--mode", "x", "1"], "no option `--mode`"),
        (&["xpath", "-p", "x", "1"], "NAME=VALUE"),
        (&["xpath", "-m", "yaml", "1"], "unknown method"),
        (&["xpath", "-o"], "needs a value"),
        (&["xpath", "--time=1", "1"], "takes no value"),
        (&["xsl"], "unknown command"),
        (&[], "usage:"),
    ] {
        let e = d.err(args);
        assert!(e.contains(text), "{args:?}: {e}");
    }
    assert!(d.ok(&["help"]).contains("usage:"));
    let version = format!("exege {}\n", env!("CARGO_PKG_VERSION"));
    assert_eq!(d.ok(&["--version"]), version);
}
