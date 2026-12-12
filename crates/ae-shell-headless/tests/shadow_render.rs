//! Shadow tree projection, cascade and document hit testing.
//! Spec: CSS Scoping §3–4, CSS Cascade 5 §6.1 and WHATWG DOM §4.8.

use ae_shell_headless::render::{RenderOptions, render_html};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn compare(body: &str, reference: &str) -> TestResult {
    let options = RenderOptions::new(96.0);
    let render = |content: &str| {
        render_html(
            &format!("<!doctype html><body style='margin:0'>{content}"),
            &options,
        )
    };
    let page = render(body)?;
    let expected = render(reference)?;
    assert_eq!(page.diagnostics.script_errors, 0);
    assert_eq!(page.diagnostics.shadow_roots_skipped, 0);
    assert_eq!(page.diagnostics.missing_element_styles, 0);
    assert_eq!((page.width, page.height), (expected.width, expected.height));
    assert!(
        page.png == expected.png,
        "shadow projection differs from reference"
    );
    Ok(())
}

#[test]
fn nested_hosts_isolate_rules_and_inherit_custom_properties() -> TestResult {
    compare(
        r#"<style>.box { background: red !important }</style>
        <div id=outer><template shadowrootmode=closed>
            <style>
              :host(#outer) { --tone: green }
              :host { --tone: red }
              :host > section { width: 37px }
              .box { background: red !important }
            </style>
            <section><template shadowrootmode=open>
                <style>
                  :host { .box { height: 13px; background: var(--tone) } }
                  :is(:host(#wrong), section) .box, body .box { background: red }
                  @scope (#outer) { .box { background: red !important } }
                </style>
                <div class=box></div>
            </template></section>
        </template><div style="height:47px"></div></div>"#,
        "<div style='width:37px;height:13px;background:green'></div>",
    )
}

#[test]
fn relative_selectors_use_the_tree_of_their_anchor() -> TestResult {
    compare(
        "<div><template shadowrootmode=open>
            <style>
              :host(:has(> aside)):has(> section b) section { height:23px; background:green }
              :host:has(aside) section, :host(:has(b)) section { background:red !important }
            </style>
            <section><b></b></section>
        </template><aside></aside></div>",
        "<div style='height:23px;background:green'></div>",
    )
}

#[test]
fn host_precedence_reverses_for_important_including_inline_styles() -> TestResult {
    compare(
        r#"<style>div { width: 39px }</style>
        <div id=target style="height:45px !important">
          <template shadowrootmode=open>
            <style>
              :host(#target) { width: 26px; height: 17px !important; background: green }
              :host:not(div), #target, * { background: red !important }
            </style>
          </template>
        </div>"#,
        "<div style='width:39px;height:17px;background:green'></div>",
    )
}

#[test]
fn slotted_rules_match_slot_and_assigned_element_in_separate_trees() -> TestResult {
    compare(
        "<div><template shadowrootmode=open>
            <style>
              :host slot[name=a]::slotted(#chosen) { width:17px; height:9px !important; background:green }
              :host slot[name=a]::slotted(.box) { background:red }
              slot, ::slotted(section) { height:50px !important }
              slot[name=b]::slotted(.box), body :host ::slotted(*) { background:red !important }
            </style>
            <slot name=a></slot><slot name=b></slot>
        </template><div class=box id=chosen slot=a style='width:27px;height:40px !important'></div></div>",
        "<div style='width:27px;height:9px;background:green'></div>",
    )
}

#[test]
fn slots_use_tree_order_fallback_and_flat_tree_inheritance() -> TestResult {
    compare(
        r#"<div><template shadowrootmode=open>
            <slot name=a style="--tone:green"><div style="height:60px"></div></slot>
            <slot name=a><div style="height:5px;background:blue"></div></slot>
            <slot></slot>
        </template><div style="height:9px;background:purple"></div><div slot=a
          style="height:7px;background:var(--tone)"></div><div slot=unmatched
          style="height:30px"></div></div>"#,
        "<div style='height:7px;background:green'></div><div style='height:5px;background:blue'></div><div style='height:9px;background:purple'></div>",
    )
}

#[test]
fn closed_script_root_paints_but_document_hits_retarget_to_host() -> TestResult {
    compare(
        r#"<div id=box></div><script>
          const root = box.attachShadow({mode:'closed'});
          root.innerHTML = '<style>:host { &::before { content:"";display:block;height:6px;background:blue } }</style><div style="height:11px;background:green"></div>';
          if (box.shadowRoot !== null || document.elementFromPoint(3, 10) !== box) {
            throw new Error('closed tree leaked');
          }
        </script>"#,
        "<div style='height:6px;background:blue'></div><div style='height:11px;background:green'></div>",
    )
}

#[test]
fn inline_block_pseudos_keep_their_own_paint_across_line_boxes() -> TestResult {
    compare(
        "<div style='width:36px;color:red'><template shadowrootmode=open>
          <style>
            :host::before, :host::after { content:'A'; display:inline-block; width:31px; height:21px }
            :host::before { background:green; color:blue }
            :host::after { background:blue; color:green }
          </style>
        </template></div>",
        "<div style='width:36px;color:red'><span style='display:inline-block;width:31px;height:21px;background:green;color:blue'>A</span><span style='display:inline-block;width:31px;height:21px;background:blue;color:green'>A</span></div>",
    )
}

#[test]
fn has_slotted_counts_whitespace_but_only_elements_match_star() -> TestResult {
    compare(
        "<div><template shadowrootmode=open>
           <style>
             slot { display:block; height:7px; background:red }
             slot:has-slotted:not(:has-slotted(*)) { background:green }
             slot[name]:not(:has-slotted) { background:blue }
           </style>
           <slot></slot><slot name=other><i></i></slot>
         </template> <!--comment--></div>",
        "<div style='height:7px;background:green'></div><div style='height:7px;background:blue'></div>",
    )
}

#[test]
fn has_slotted_matches_siblings_in_the_assigned_elements_tree() -> TestResult {
    compare(
        "<div><template shadowrootmode=open>
           <style>
             :host:has(> slot:has-slotted(.first)) { --tone:green }
             slot[name] { display:block; height:13px; background:red }
             :has-slotted(.first) + :has-slotted(div + div) { background:var(--tone) }
             slot:has-slotted(.descendant) { background:red !important }
           </style>
           <slot></slot><slot name=last></slot>
         </template><div class=first></div><div slot=last><i class=descendant></i></div></div>",
        "<div style='height:13px;background:green'></div>",
    )
}

#[test]
fn reprojection_expands_fallback_and_respects_shadow_boundaries() -> TestResult {
    compare(
        "<div><template shadowrootmode=closed>
           <section><template shadowrootmode=open>
             <style>
               slot { display:block; height:11px; background:red }
               @scope (.wrap) {
                 :scope > slot:has-slotted(:is(section .fallback)) { background:green }
                 :scope > slot[name]:not(:has-slotted) { background:blue }
               }
               slot:has-slotted(:is(body .fallback)), slot:has-slotted(slot) { background:red !important }
             </style>
             <div class=wrap><slot></slot><slot name=empty></slot></div>
           </template><slot><i class=fallback></i></slot><slot name=missing slot=empty></slot></section>
         </template><!--no light text--></div>",
        "<div style='height:11px;background:green'></div><div style='height:11px;background:blue'></div>",
    )
}

#[test]
fn light_tree_slot_elements_are_not_projection_points() -> TestResult {
    compare(
        "<style>slot:has-slotted { display:block; height:30px; background:red }</style>
         <div><template shadowrootmode=open>
           <style>
             slot { display:block; height:9px; background:red }
             :has-slotted(slot) { background:green }
           </style>
           <slot></slot>
         </template><slot><i></i></slot></div>",
        "<div style='height:9px;background:green'></div>",
    )
}

#[test]
fn reprojected_rules_cascade_by_encapsulation_before_specificity() -> TestResult {
    compare(
        "<div><template shadowrootmode=open>
           <style>
             ::slotted(*) { background:green }
             ::slotted(#box) { height:24px !important }
             .inner ::slotted(*) { background:red !important }
           </style>
           <section><template shadowrootmode=closed>
             <style>
               .inner ::slotted(#box) { background:red; width:29px }
               ::slotted(*) { height:8px !important }
               ::slotted(slot) { display:none !important }
             </style>
             <div class=inner><slot></slot></div>
           </template><slot></slot></section>
         </template><div id=box></div></div>",
        "<div style='width:29px;height:8px;background:green'></div>",
    )
}

#[test]
fn slot_borders_participate_in_sizing_after_variable_substitution() -> TestResult {
    compare(
        "<div style='width:41px;background:red'><template shadowrootmode=open>
           <slot style='--edge:solid 5px green; display:block; border:var(--edge); border-bottom:green solid 2px'></slot>
         </template><div style='height:17px;background:green'></div></div>",
        "<div style='width:41px;height:24px;background:green'></div>",
    )
}

#[test]
fn inline_host_splits_around_slotted_blocks_without_repeating_children() -> TestResult {
    compare(
        "<div><span><template shadowrootmode=closed>A<slot></slot>B</template><span style='display:block;height:7px;background:green'></span></span></div>",
        "<div>A<div style='height:7px;background:green'></div>B</div>",
    )
}

#[test]
fn slotted_inline_pseudos_keep_separate_origins_and_colors() -> TestResult {
    compare(
        "<style>.target::before{content:'A'}</style><div><template shadowrootmode=open>
          <style>
            ::slotted(span)::before { content:'X';color:green }
            ::slotted(span)::after { content:'B';color:blue }
            ::slotted(.other)::after { color:red }
          </style>
          <slot></slot>
        </template><span class=target>Q</span></div>",
        "<div><span style='color:green'>A</span>Q<span style='color:blue'>B</span></div>",
    )
}

#[test]
fn slotted_disclosure_content_excludes_the_first_summary() -> TestResult {
    compare(
        "<div><template shadowrootmode=open>
          <style>::slotted(details)::details-content {color:green}</style><slot></slot>
         </template><details open><summary>S</summary>Q<span>T</span></details><details><summary>B</summary>X</details></div>",
        "<div><div>S</div><div style='color:green'>Q<span>T</span></div><div>B</div></div>",
    )
}

#[test]
fn generated_text_tracks_nested_slot_inheritance_and_dynamic_rules() -> TestResult {
    compare(
        r"<div id=outer><template shadowrootmode=open>
           <section><template shadowrootmode=closed>
             <style>
               slot { color:red }
               ::slotted(span)::before {content:'A'; color:inherit}
               ::slotted(span)::after {content:'X'; color:red}
               ::slotted(.active)::after {content:'B'; color:blue}
             </style>
             <slot></slot>
           </template><slot></slot></section>
         </template><span id=target>Q</span></div>
         <script>
           window.onload = function() {
             document.elementFromPoint(1, 1);
             outer.shadowRoot.querySelector('slot').setAttribute('style', 'color:green');
             target.classList.add('active');
           }
         </script>",
        "<div><span style='color:green'>A</span><span style='color:green'>Q</span><span style='color:blue'>B</span></div>",
    )
}
