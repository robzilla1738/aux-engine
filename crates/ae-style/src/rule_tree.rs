//! Stylo-style rule tree: shared ordered cascade paths enabling style-sharing cache keys.
//!
//! Spec: implementation technique from Servo Stylo. The tree deduplicates identical ordered
//! rule sequences so two elements with the same winning rules share one path node, which in
//! turn keys the style-sharing cache.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};

/// Key identifying one rule application step: stylesheet instance, rule index within it,
/// and the cascade sort order of insertion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RuleStep {
    /// Stylesheet identity (position in the resolver's sheet list).
    pub sheet: u32,
    /// Compiled rule index within the stylesheet.
    pub rule: u32,
}

/// One node in the rule tree.
#[derive(Debug)]
pub struct RuleNode {
    parent: Option<Weak<RuleNode>>,
    step: Option<RuleStep>,
    depth: u32,
    children: RefCell<HashMap<RuleStep, Rc<RuleNode>>>,
}

impl RuleNode {
    /// Depth of this path (number of applied rules).
    #[must_use]
    pub const fn depth(&self) -> u32 {
        self.depth
    }

    /// Step represented by this node (`None` for the root).
    #[must_use]
    pub const fn step(&self) -> Option<RuleStep> {
        self.step
    }

    /// Parent node (`None` for the root).
    #[must_use]
    pub fn parent(&self) -> Option<Rc<RuleNode>> {
        self.parent.as_ref().and_then(Weak::upgrade)
    }
}

/// Shared rule tree for one style resolution pass.
#[derive(Debug)]
pub struct RuleTree {
    root: Rc<RuleNode>,
}

impl Default for RuleTree {
    fn default() -> Self {
        Self::new()
    }
}

impl RuleTree {
    /// Creates a tree with an empty root path.
    #[must_use]
    pub fn new() -> Self {
        Self {
            root: Rc::new(RuleNode {
                parent: None,
                step: None,
                depth: 0,
                children: RefCell::new(HashMap::new()),
            }),
        }
    }

    /// Root (empty) path.
    #[must_use]
    pub fn root(&self) -> Rc<RuleNode> {
        Rc::clone(&self.root)
    }

    /// Extends `path` with `step`, reusing an existing child when the same ordered rule
    /// sequence was inserted before.
    #[must_use]
    pub fn insert(&self, path: &Rc<RuleNode>, step: RuleStep) -> Rc<RuleNode> {
        if let Some(existing) = path.children.borrow().get(&step) {
            return Rc::clone(existing);
        }
        let node = Rc::new(RuleNode {
            parent: Some(Rc::downgrade(path)),
            step: Some(step),
            depth: path.depth + 1,
            children: RefCell::new(HashMap::new()),
        });
        path.children.borrow_mut().insert(step, Rc::clone(&node));
        node
    }

    /// Builds a path by inserting `steps` in cascade order from the root.
    #[must_use]
    pub fn path(&self, steps: &[RuleStep]) -> Rc<RuleNode> {
        let mut node = self.root();
        for step in steps {
            node = self.insert(&node, *step);
        }
        node
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_sequences_share_nodes() {
        let tree = RuleTree::new();
        let a = tree.path(&[
            RuleStep { sheet: 0, rule: 1 },
            RuleStep { sheet: 0, rule: 5 },
        ]);
        let b = tree.path(&[
            RuleStep { sheet: 0, rule: 1 },
            RuleStep { sheet: 0, rule: 5 },
        ]);
        assert!(Rc::ptr_eq(&a, &b));
        assert_eq!(a.depth(), 2);
        let c = tree.path(&[RuleStep { sheet: 0, rule: 1 }]);
        assert!(!Rc::ptr_eq(&a, &c));
        match a.parent() {
            Some(parent) => assert!(Rc::ptr_eq(&c, &parent)),
            None => assert_eq!(a.depth(), 0, "parent must exist"),
        }
    }
}
