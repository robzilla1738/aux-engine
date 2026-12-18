#![allow(clippy::expect_used)]
use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, TextStyle, col};

struct S {
    field: rune::TextEdit,
}

fn view(s: &S, _: &mut Cx<S>) -> El {
    col().size(400.0, 100.0).child(
        rune::text_input(&s.field, TextStyle::new(13.0, 400.0))
            .key("omnibox")
            .single_line()
            .on_edit(|s: &mut S| &mut s.field),
    )
}

#[test]
fn typed_keys_land_in_the_model() {
    let mut rt = Runtime::new(
        S {
            field: rune::TextEdit::default(),
        },
        view,
        (400.0, 100.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("omnibox", true));
    rt.frame(0.016);
    for ch in ['h', 'i'] {
        rt.key(KeyEvent {
            key: Key::Text(ch.to_string()),
            mods: Mods::default(),
        });
        rt.frame(0.032);
    }
    println!("text={:?}", rt.state.field.text);
    assert_eq!(rt.state.field.text, "hi");
}
