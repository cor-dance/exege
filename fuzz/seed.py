#!/usr/bin/env python3
"""Fill fuzz/corpus/<target> with a few inputs to start from.

Run from the repository root. Give the directory of the QT4 tests to add
the strings that its cases parse. The corpus is not in git.
"""

import hashlib
import html
import pathlib
import re
import sys

CORPUS = pathlib.Path(__file__).parent / "corpus"

GRAMMARS = [
    ("S = 'a'+.", "aaa"),
    ("date: year, -'-', month. @year: d, d. month: d; d, d. -d: ['0'-'9'].",
     "24-12"),
    ("S: (A; B)**','. A>x: [L]*. ^B: ~['a'; #30-#39; Nd]?, +'!'.", "b,c"),
    ("S: E. E: E, ['+*'], E; 'n'.", "n+n*n"),
    ("ixml version '1.0'. {c {d}} S: -A, B++(',', ' '). A: . B: #a; \"x\"\"\".",
     'x", x"'),
]

DOCUMENTS = [
    ["<!DOCTYPE r [<!ELEMENT r (a,b?)+><!ELEMENT a (#PCDATA|b)*>"
     "<!ELEMENT b EMPTY><!ATTLIST a i ID #REQUIRED k (x|y) 'x' "
     "r IDREFS #IMPLIED n NMTOKEN #FIXED 'z'><!ENTITY e 'E&#65;'>]>"
     "<r> <a i='a' r='a'>&e;</a><b/></r>"],
    ["<!DOCTYPE r SYSTEM 'a'><r/>",
     "<?xml version='1.0'?><!ENTITY % m '(a)*'><!ELEMENT r %m;>"
     "<![%i;[<!ELEMENT a ANY>]]>"],
    ["<!DOCTYPE r PUBLIC 'p' 'a' [<!ENTITY % i 'INCLUDE'>"
     "<!ENTITY x SYSTEM 'b'>]><r>&x;</r>",
     "<![%i;[<!ELEMENT r (#PCDATA)><![IGNORE[ ]]>]]><!-- c -->", "text"],
    ["<!DOCTYPE r [<!ENTITY % f SYSTEM 'a'> %f; <!NOTATION n SYSTEM 'n'>"
     "<!ENTITY u SYSTEM 'u' NDATA n>]><r e='u'/>",
     "<!ELEMENT r EMPTY><!ATTLIST r e ENTITY #IMPLIED>"],
]

JSON = [
    '{"a":[1,-2.50e+3,true,false,null],"b\\u00e9\\n":"\\ud83d\\ude00"}',
    '\ufeff[[],{},"\\/\\b\\ud800","",0,1e400]',
    '{"a":1,"a":2}',
]

CSV = [
    'name,"a ""b""",\r\n1, x ,\n\n"line\nline",,3\n#no\n',
    "a;b\tc\n'q''q';\n",
    "é,é\n",
]


def add(target, text):
    data = text.encode("utf-8", "surrogatepass")[:4096]
    name = hashlib.sha1(data).hexdigest()
    (CORPUS / target / name).write_bytes(data)


def flagged(target, text, flags):
    for flag in flags:
        add(target, chr(flag) + text)


def strings(path):
    """The string literals in the XPath of a test set."""
    text = path.read_text("utf-8")
    for case in re.findall(r"<test>(.*?)</test>", text, re.S):
        case = case.strip()
        if case.startswith("<![CDATA["):
            case = case[9:-3]
        else:
            case = html.unescape(case)
        for found in re.findall(r"'((?:[^']|'')*)'|\"((?:[^\"]|\"\")*)\"", case):
            single, double = found
            yield single.replace("''", "'") or double.replace('""', '"')


def main():
    for target in ("json", "csv", "ixml", "dtd"):
        (CORPUS / target).mkdir(parents=True, exist_ok=True)
    for text in JSON:
        flagged("json", text, range(0, 32, 5))
    for text in CSV:
        flagged("csv", text, (0, 1, 2, 3, 12, 24, 36, 48, 104, 127))
    for grammar, text in GRAMMARS:
        add("ixml", f"{grammar}\0{text}")
    for files in DOCUMENTS:
        flagged("dtd", "\0".join(files), (0, 1))
    if len(sys.argv) > 1:
        tests = pathlib.Path(sys.argv[1]) / "fn"
        for name in ("parse-json", "json-to-xml", "xml-to-json"):
            for text in strings(tests / f"{name}.xml"):
                flagged("json", text, (0, 5))
        for name in ("parse-csv", "csv-to-xml"):
            for text in strings(tests / f"{name}.xml"):
                flagged("csv", text, (0, 40))
        for text in strings(tests / "invisible-xml.xml"):
            add("ixml", f"{text}\0a")
        for text in strings(tests / "parse-xml.xml"):
            if "<!" in text:
                flagged("dtd", text, (0, 1))
    for target in ("json", "csv", "ixml", "dtd"):
        print(target, len(list((CORPUS / target).iterdir())))


if __name__ == "__main__":
    main()
