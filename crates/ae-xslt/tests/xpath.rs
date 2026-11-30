#![forbid(unsafe_code)]

use ae_xslt::{XPathResult, evaluate_xpath};

const DOC: &str = r#"<root xmlns:n="urn:n" xml:lang="en-US"><a id="a1" n:k="v">A<x>1</x><x>2</x></a><b id="b1"><!--c--><?pi data?>B</b><n:c>C</n:c>tail</root>"#;

fn eval(expr: &str) -> XPathResult {
    let result = evaluate_xpath(DOC, expr);
    assert!(result.is_ok(), "{expr}: {:?}", result.err());
    match result {
        Ok(value) => value,
        Err(_) => XPathResult::Empty,
    }
}
fn number(expr: &str) -> f64 {
    let result = eval(expr);
    assert!(
        matches!(result, XPathResult::Number(_)),
        "{expr}: {result:?}"
    );
    match result {
        XPathResult::Number(n) => n,
        _ => f64::NAN,
    }
}
fn boolean(expr: &str) -> bool {
    let result = eval(expr);
    assert!(
        matches!(result, XPathResult::Boolean(_)),
        "{expr}: {result:?}"
    );
    match result {
        XPathResult::Boolean(b) => b,
        _ => false,
    }
}
fn string(expr: &str) -> String {
    let result = eval(expr);
    assert!(
        matches!(result, XPathResult::String(_)),
        "{expr}: {result:?}"
    );
    match result {
        XPathResult::String(s) => s,
        _ => String::new(),
    }
}
fn node_count(expr: &str) -> usize {
    let result = eval(expr);
    assert!(
        matches!(result, XPathResult::Nodes(_) | XPathResult::Empty),
        "{expr}: {result:?}"
    );
    match result {
        XPathResult::Nodes(n) => n.len(),
        _ => 0,
    }
}

#[test]
fn location_paths_predicates_and_axes() {
    assert_eq!(number("count(/root/*)"), 3.0);
    assert_eq!(number("count(/root/a/x)"), 2.0);
    assert_eq!(string("string(/root/a/x[2])"), "2");
    assert_eq!(string("string(/root/a[@id='a1'])"), "A12");
    assert_eq!(node_count("/root/a/attribute::*"), 2);
    assert_eq!(node_count("/root/a/self::*"), 1);
    assert_eq!(node_count("/root/a/x/parent::*"), 1);
    assert_eq!(node_count("/root/a/x/ancestor::*"), 2);
    assert_eq!(node_count("/root/a/x/ancestor-or-self::*"), 4);
    assert_eq!(node_count("/root/a/descendant::*"), 2);
    assert_eq!(node_count("/root/a/descendant-or-self::*"), 3);
    assert_eq!(node_count("/root/a/x[1]/following-sibling::*"), 1);
    assert_eq!(node_count("/root/a/x[2]/preceding-sibling::*"), 1);
    assert_eq!(node_count("/root/a/x[1]/following::*"), 3);
    assert_eq!(node_count("/root/b/preceding::*"), 3);
    assert_eq!(node_count("/root/a/namespace::*"), 2);
    assert_eq!(node_count("/root/child::a/child::x"), 2);
    assert_eq!(node_count("//x"), 2);
    assert_eq!(node_count("/root/a//x"), 2);
}

#[test]
fn operators_and_node_set_comparisons() {
    assert!(boolean("/root/a/x = 1"));
    assert!(boolean("/root/a/x = 2"));
    assert!(!boolean("/root/a/x = 3"));
    assert!(boolean("/root/a/x != 3"));
    assert!(boolean("/root/a/x < 2"));
    assert!(boolean("1 + 2 * 3 = 7"));
    assert!(boolean("10 div 4 = 2.5"));
    assert!(boolean("10 mod 4 = 2"));
    assert!(boolean("true() and not(false())"));
    assert!(boolean("boolean(/root/a | /root/b)"));
    assert_eq!(node_count("/root/a | /root/b"), 2);
}

#[test]
fn core_function_library() {
    assert_eq!(number("count(/root/*)"), 3.0);
    assert_eq!(string("name(/root/n:c)"), "n:c");
    assert_eq!(string("local-name(/root/n:c)"), "c");
    assert_eq!(string("namespace-uri(/root/n:c)"), "urn:n");
    assert_eq!(string("concat('a','b','c')"), "abc");
    assert!(boolean("starts-with('abcdef','abc')"));
    assert!(boolean("contains('abcdef','cde')"));
    assert_eq!(string("substring-before('a:b',':')"), "a");
    assert_eq!(string("substring-after('a:b',':')"), "b");
    assert_eq!(string("substring('abcdef',2,3)"), "bcd");
    assert_eq!(number("string-length('héllo')"), 5.0);
    assert_eq!(string("normalize-space('  a   b  ')"), "a b");
    assert_eq!(string("translate('abc','ac','xy')"), "xby");
    assert!(boolean("boolean(/root/a)"));
    assert!(!boolean("not(/root/a)"));
    assert!(boolean("boolean(/root[lang('en')])"));
    assert!(boolean("boolean(/root[lang('en-US')])"));
    assert!(!boolean("boolean(/root[lang('fr')])"));
    assert_eq!(number("number(' 2.5 ')"), 2.5);
    assert_eq!(number("sum(/root/a/x)"), 3.0);
    assert_eq!(number("floor(2.8)"), 2.0);
    assert_eq!(number("ceiling(2.1)"), 3.0);
    assert_eq!(number("round(2.5)"), 3.0);
    assert_eq!(number("count(id('a1'))"), 1.0);
}

#[test]
fn filter_expressions_and_positions() {
    assert_eq!(string("string((/root/*)[2])"), "B");
    assert_eq!(node_count("(/root/*)[position()=last()]"), 1);
    assert_eq!(node_count("/root/*[position()=2]"), 1);
    assert_eq!(string("string(/root/a/x[position()=last()])"), "2");
}

#[test]
fn reverse_axis_predicates_use_axis_order() {
    let doc = "<a><b><c/></b></a>";
    let result = evaluate_xpath(doc, "/a/b/c/ancestor::*[1]");
    assert!(
        matches!(&result, Ok(XPathResult::Nodes(nodes)) if nodes[0].starts_with("<b>")),
        "unexpected {result:?}"
    );
    let doc = "<a><x/><y/><z/></a>";
    let result = evaluate_xpath(doc, "/a/z/preceding-sibling::*[1]");
    assert!(
        matches!(&result, Ok(XPathResult::Nodes(nodes)) if nodes[0].starts_with("<y")),
        "unexpected {result:?}"
    );
}

#[test]
fn xpath_lexical_and_data_model_edges() {
    assert!(matches!(
        evaluate_xpath("<a>1e3</a>", "number(/a)"),
        Ok(XPathResult::Number(n)) if n.is_nan()
    ));
    assert_eq!(string("normalize-space('  a   b\t c  ')"), "a  b c");
    assert_eq!(string("name(/root/b/processing-instruction())"), "pi");
    assert_eq!(string("substring('12345',0,3)"), "12");
    assert_eq!(string("substring('12345',1.5,2.6)"), "234");
    assert!(evaluate_xpath(DOC, "concat('x')").is_err());
    assert!(evaluate_xpath(DOC, "string-length('x','y')").is_err());
    assert_eq!(node_count("/root/namespace::*"), 2); // declared n plus implicit xml
}

#[test]
fn doctype_is_not_in_xpath_child_data_model() {
    let doc = "<!DOCTYPE a><a><b/></a>";
    assert_eq!(
        match evaluate_xpath(doc, "count(/node())") {
            Ok(XPathResult::Number(n)) => n,
            _ => f64::NAN,
        },
        1.0
    );
}

#[test]
fn unprefixed_qname_does_not_use_default_namespace() {
    let result = evaluate_xpath(r#"<a xmlns="urn:default"><b>wrong</b></a>"#, "/a/b");
    assert!(
        matches!(result, Ok(XPathResult::Empty)),
        "unprefixed XPath QName matched default namespace: {result:?}"
    );
}
