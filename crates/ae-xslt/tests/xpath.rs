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

#[test]
fn xpath_ieee754_numbers_negative_values_and_comparisons() {
    assert_eq!(number("(-5) + 10"), 5.0);
    assert_eq!(number("0 - 1 - 1"), -2.0);
    assert!(boolean("(-1) < 0"));
    assert_eq!(number("number('-3.5')"), -3.5);
    assert_eq!(number("number(' -.5 ')"), -0.5);
    assert_eq!(number("number(true())"), 1.0);
    assert_eq!(number("number(false())"), 0.0);
    assert!(!boolean("number('a') = number('b')"));
    assert!(boolean("number('a') != number('b')"));
    assert!(boolean("(1 div 0) > 5"));
    assert!(boolean("(-1 div 0) < 0"));
    assert!(boolean("(-0) = 0"));
    assert_eq!(string("string(-0)"), "0");
    assert!(boolean("(/root/missing) = false()"));
    // XPath 1.0 §4.4: round(-0.5) is negative zero, so its reciprocal is -Infinity.
    assert_eq!(string("string(1 div round(-0.5))"), "-Infinity");
}

#[test]
fn xpath_deep_nesting_returns_error_instead_of_stack_overflow() {
    let parens = format!("{}1{}", "(".repeat(20_000), ")".repeat(20_000));
    assert!(evaluate_xpath("<r/>", &parens).is_err());

    let unary = format!("{}1", "-".repeat(20_000));
    assert!(evaluate_xpath("<r/>", &unary).is_err());

    let preds = format!("r{}1{}", "[".repeat(20_000), "]".repeat(20_000));
    assert!(evaluate_xpath("<r/>", &preds).is_err());
}

#[test]
fn step_predicates_are_per_context_node_and_filters_use_document_order() -> Result<(), String> {
    let doc = "<a><b><x>1</x><x>2</x></b><b><x>3</x></b></a>";
    let count = |expr: &str| -> Result<f64, String> {
        match evaluate_xpath(doc, expr).map_err(|e| e.to_string())? {
            XPathResult::Number(n) => Ok(n),
            other => Err(format!("{expr}: {other:?}")),
        }
    };
    let text = |expr: &str| -> Result<String, String> {
        match evaluate_xpath(doc, expr).map_err(|e| e.to_string())? {
            XPathResult::String(s) => Ok(s),
            other => Err(format!("{expr}: {other:?}")),
        }
    };
    // `//x[1]` is the first x child of each parent. `(//x)[1]` is the first x in the document.
    assert_eq!(count("count(//x[1])")?, 2.0);
    assert_eq!(count("count((//x)[1])")?, 1.0);
    assert_eq!(text("string((//x)[2])")?, "2");
    assert_eq!(text("string((//x[1])[2])")?, "3");
    assert_eq!(text("string(/a/b[position()=2][1]/x)")?, "3");
    assert_eq!(count("count(/a/b[position()=2][2])")?, 0.0);
    Ok(())
}

#[test]
fn namespace_nodes_and_principal_node_type_follow_xpath() -> Result<(), String> {
    assert_eq!(
        string("local-name(/root/namespace::*[local-name()='n'])"),
        "n"
    );
    assert_eq!(string("name(/root/namespace::*[local-name()='n'])"), "n");
    assert_eq!(
        string("namespace-uri(/root/namespace::*[local-name()='n'])"),
        ""
    );
    assert_eq!(
        string("string(/root/namespace::*[local-name()='n'])"),
        "urn:n"
    );
    assert_eq!(node_count("/root/a/attribute::*/self::*"), 0);
    assert_eq!(node_count("/root/a/attribute::*/self::node()"), 2);

    let doc = r#"<a xmlns="urn:a"><b xmlns=""/></a>"#;
    let count = |expr: &str| -> Result<f64, String> {
        match evaluate_xpath(doc, expr).map_err(|e| e.to_string())? {
            XPathResult::Number(n) => Ok(n),
            other => Err(format!("{expr}: {other:?}")),
        }
    };
    // Unprefixed names do not match the default namespace, so select with `*`.
    assert_eq!(count("count(/*/namespace::*)")?, 2.0);
    assert_eq!(count("count(/*/*/namespace::*)")?, 1.0);
    let default_ns = match evaluate_xpath(doc, "string(/*/namespace::*[local-name()=''])")
        .map_err(|e| e.to_string())?
    {
        XPathResult::String(s) => s,
        other => return Err(format!("{other:?}")),
    };
    assert_eq!(default_ns, "urn:a");
    Ok(())
}

#[test]
fn bare_xpath_document_errors_and_unparsed_entity_uri_reads_the_source() -> Result<(), String> {
    let missing = evaluate_xpath("<r/>", "document('a.xml')").map_err(|error| error.to_string());
    if missing.is_ok() {
        return Err(format!(
            "document() without a loader succeeded: {missing:?}"
        ));
    }
    let stylesheet = evaluate_xpath("<r/>", "document('')").map_err(|error| error.to_string());
    match stylesheet {
        Err(error) if error.contains("no stylesheet") => {}
        other => return Err(format!("document('') from XPath: {other:?}")),
    }
    let xml = r#"<!DOCTYPE r [<!ENTITY logo SYSTEM "logo.gif" NDATA gif>]><r/>"#;
    match evaluate_xpath(xml, "unparsed-entity-uri('logo')").map_err(|error| error.to_string())? {
        XPathResult::String(uri) if uri == "logo.gif" => {}
        other => return Err(format!("unparsed-entity-uri: {other:?}")),
    }
    match evaluate_xpath(xml, "unparsed-entity-uri('absent')").map_err(|error| error.to_string())? {
        XPathResult::String(uri) if uri.is_empty() => {}
        other => return Err(format!("absent entity: {other:?}")),
    }
    Ok(())
}
