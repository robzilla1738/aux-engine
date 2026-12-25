//! Immutable B+ tree.
//!
//! Published nodes live in an `Arc` and are never mutated. A write allocates
//! the path from the root to the edited leaf and shares every other node.
//! Branch separators are the first key of the right child. Leaves hold every
//! value, so a range scan does not visit values stored in internal nodes.

use std::sync::Arc;

use crate::KvError;

const MAX_KEYS: usize = 32;
const MIN_KEYS: usize = MAX_KEYS / 2;
const MAX_CHILDREN: usize = MAX_KEYS + 1;

pub(crate) struct Leaf {
    keys: Vec<Vec<u8>>,
    values: Vec<Vec<u8>>,
}

pub(crate) struct Branch {
    keys: Vec<Vec<u8>>,
    children: Vec<Arc<Node>>,
}

pub(crate) enum Node {
    Leaf(Leaf),
    Branch(Branch),
}

enum Inserted {
    Single(Arc<Node>),
    Split {
        left: Arc<Node>,
        separator: Vec<u8>,
        right: Arc<Node>,
    },
}

enum Removed {
    Missing,
    Done(Arc<Node>),
    Underflow(Arc<Node>),
}

enum Side {
    Left,
    Right,
}

/// Inclusive or exclusive end of a [`super::KeyRange`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Bound {
    /// No key limit on this side.
    Unbounded,
    /// The key is part of the range.
    Included(Vec<u8>),
    /// The key is the first key outside the range.
    Excluded(Vec<u8>),
}

/// Bounds for an ordered scan. Comparisons are raw byte order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyRange {
    /// Lower bound.
    pub lower: Bound,
    /// Upper bound.
    pub upper: Bound,
}

impl KeyRange {
    /// Every key.
    #[must_use]
    pub fn all() -> Self {
        Self {
            lower: Bound::Unbounded,
            upper: Bound::Unbounded,
        }
    }
}

struct Frame {
    node: Arc<Node>,
    next: usize,
}

enum Step {
    Yield(Vec<u8>, Vec<u8>),
    Descend(Arc<Node>),
    Pop,
    Done,
}

/// Owned scan of one immutable tree.
#[must_use]
pub(crate) struct Scan {
    stack: Vec<Frame>,
    upper: Bound,
}

impl std::fmt::Debug for Scan {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Scan").finish_non_exhaustive()
    }
}

impl Iterator for Scan {
    type Item = (Vec<u8>, Vec<u8>);

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            match step(&mut self.stack, &self.upper) {
                Step::Yield(key, value) => return Some((key, value)),
                Step::Descend(child) => self.stack.push(Frame {
                    node: child,
                    next: 0,
                }),
                Step::Pop => {
                    self.stack.pop();
                }
                Step::Done => {
                    self.stack.clear();
                    return None;
                }
            }
        }
    }
}

pub(crate) fn empty_root() -> Arc<Node> {
    leaf_node(Vec::new(), Vec::new())
}

pub(crate) fn get<'a>(node: &'a Node, key: &[u8]) -> Option<&'a [u8]> {
    match node {
        Node::Leaf(leaf) => {
            let index = leaf
                .keys
                .binary_search_by(|probe| probe.as_slice().cmp(key))
                .ok()?;
            leaf.values.get(index).map(Vec::as_slice)
        }
        Node::Branch(branch) => {
            let index = child_index(&branch.keys, key);
            let child = branch.children.get(index)?;
            get(child, key)
        }
    }
}

/// The greatest entry in `node` that `upper` admits.
pub(crate) fn last<'a>(node: &'a Node, upper: &Bound) -> Option<(&'a [u8], &'a [u8])> {
    match node {
        Node::Leaf(leaf) => {
            let end = match upper {
                Bound::Unbounded => leaf.keys.len(),
                Bound::Included(key) => lower_index(leaf, &Bound::Excluded(key.clone())),
                Bound::Excluded(key) => lower_index(leaf, &Bound::Included(key.clone())),
            };
            let index = end.checked_sub(1)?;
            Some((leaf.keys.get(index)?, leaf.values.get(index)?))
        }
        Node::Branch(branch) => {
            let start = match upper {
                Bound::Unbounded => branch.children.len().saturating_sub(1),
                Bound::Included(key) | Bound::Excluded(key) => child_index(&branch.keys, key),
            };
            (0..=start)
                .rev()
                .find_map(|index| last(branch.children.get(index)?, upper))
        }
    }
}

pub(crate) fn value_len(node: &Node, key: &[u8]) -> Option<usize> {
    get(node, key).map(<[u8]>::len)
}

pub(crate) fn insert(root: &Arc<Node>, key: &[u8], value: Vec<u8>) -> Result<Arc<Node>, KvError> {
    Ok(finish(put(root, key, value)?))
}

pub(crate) fn delete(root: &Arc<Node>, key: &[u8]) -> Result<Arc<Node>, KvError> {
    match remove(root, key, true)? {
        Removed::Missing => Ok(Arc::clone(root)),
        Removed::Done(node) | Removed::Underflow(node) => Ok(collapse(node)),
    }
}

pub(crate) fn scan(root: &Arc<Node>, range: &KeyRange) -> Scan {
    let mut stack = Vec::new();
    descend(&mut stack, Arc::clone(root), &range.lower);
    Scan {
        stack,
        upper: range.upper.clone(),
    }
}

fn leaf_node(keys: Vec<Vec<u8>>, values: Vec<Vec<u8>>) -> Arc<Node> {
    Arc::new(Node::Leaf(Leaf { keys, values }))
}

fn branch_node(keys: Vec<Vec<u8>>, children: Vec<Arc<Node>>) -> Arc<Node> {
    Arc::new(Node::Branch(Branch { keys, children }))
}

fn finish(inserted: Inserted) -> Arc<Node> {
    match inserted {
        Inserted::Single(node) => node,
        Inserted::Split {
            left,
            separator,
            right,
        } => branch_node(vec![separator], vec![left, right]),
    }
}

fn collapse(node: Arc<Node>) -> Arc<Node> {
    match node.as_ref() {
        Node::Branch(branch) if branch.children.len() == 1 => Arc::clone(&branch.children[0]),
        _ => node,
    }
}

fn child_index(keys: &[Vec<u8>], key: &[u8]) -> usize {
    match keys.binary_search_by(|probe| probe.as_slice().cmp(key)) {
        Ok(index) => index + 1,
        Err(index) => index,
    }
}

fn put(node: &Arc<Node>, key: &[u8], value: Vec<u8>) -> Result<Inserted, KvError> {
    match node.as_ref() {
        Node::Leaf(leaf) => put_leaf(leaf, key, value),
        Node::Branch(branch) => put_branch(branch, key, value),
    }
}

fn put_leaf(leaf: &Leaf, key: &[u8], value: Vec<u8>) -> Result<Inserted, KvError> {
    if leaf.keys.len() != leaf.values.len() {
        return Err(KvError::Corrupt);
    }
    let mut keys = leaf.keys.clone();
    let mut values = leaf.values.clone();
    match keys.binary_search_by(|probe| probe.as_slice().cmp(key)) {
        Ok(index) => {
            let Some(slot) = values.get_mut(index) else {
                return Err(KvError::Corrupt);
            };
            *slot = value;
        }
        Err(index) => {
            keys.insert(index, key.to_vec());
            values.insert(index, value);
        }
    }
    if keys.len() <= MAX_KEYS {
        return Ok(Inserted::Single(leaf_node(keys, values)));
    }
    split_leaf(keys, values)
}

fn split_leaf(mut keys: Vec<Vec<u8>>, mut values: Vec<Vec<u8>>) -> Result<Inserted, KvError> {
    if keys.len() != values.len() || keys.len() < 2 {
        return Err(KvError::Corrupt);
    }
    let mid = keys.len() / 2;
    let right_keys = keys.split_off(mid);
    let right_values = values.split_off(mid);
    let Some(separator) = right_keys.first().cloned() else {
        return Err(KvError::Corrupt);
    };
    Ok(Inserted::Split {
        left: leaf_node(keys, values),
        separator,
        right: leaf_node(right_keys, right_values),
    })
}

fn put_branch(branch: &Branch, key: &[u8], value: Vec<u8>) -> Result<Inserted, KvError> {
    let index = child_index(&branch.keys, key);
    let Some(child) = branch.children.get(index) else {
        return Err(KvError::Corrupt);
    };
    let mut keys = branch.keys.clone();
    let mut children = branch.children.clone();
    match put(child, key, value)? {
        Inserted::Single(updated) => {
            children[index] = updated;
            Ok(Inserted::Single(branch_node(keys, children)))
        }
        Inserted::Split {
            left,
            separator,
            right,
        } => {
            children[index] = left;
            keys.insert(index, separator);
            children.insert(index + 1, right);
            if children.len() <= MAX_CHILDREN {
                Ok(Inserted::Single(branch_node(keys, children)))
            } else {
                split_branch(keys, children)
            }
        }
    }
}

fn split_branch(mut keys: Vec<Vec<u8>>, mut children: Vec<Arc<Node>>) -> Result<Inserted, KvError> {
    if keys.len() < 3 || children.len() != keys.len() + 1 {
        return Err(KvError::Corrupt);
    }
    let mid = keys.len() / 2;
    let right_keys = keys.split_off(mid + 1);
    let Some(separator) = keys.pop() else {
        return Err(KvError::Corrupt);
    };
    let right_children = children.split_off(mid + 1);
    Ok(Inserted::Split {
        left: branch_node(keys, children),
        separator,
        right: branch_node(right_keys, right_children),
    })
}

fn remove(node: &Arc<Node>, key: &[u8], is_root: bool) -> Result<Removed, KvError> {
    match node.as_ref() {
        Node::Leaf(leaf) => remove_leaf(leaf, key, is_root),
        Node::Branch(branch) => remove_branch(branch, key, is_root),
    }
}

fn remove_leaf(leaf: &Leaf, key: &[u8], is_root: bool) -> Result<Removed, KvError> {
    if leaf.keys.len() != leaf.values.len() {
        return Err(KvError::Corrupt);
    }
    let Ok(index) = leaf
        .keys
        .binary_search_by(|probe| probe.as_slice().cmp(key))
    else {
        return Ok(Removed::Missing);
    };
    let mut keys = leaf.keys.clone();
    let mut values = leaf.values.clone();
    keys.remove(index);
    values.remove(index);
    let len = keys.len();
    let node = leaf_node(keys, values);
    if is_root || len >= MIN_KEYS {
        Ok(Removed::Done(node))
    } else {
        Ok(Removed::Underflow(node))
    }
}

fn remove_branch(branch: &Branch, key: &[u8], is_root: bool) -> Result<Removed, KvError> {
    let index = child_index(&branch.keys, key);
    let Some(child) = branch.children.get(index) else {
        return Err(KvError::Corrupt);
    };
    match remove(child, key, false)? {
        Removed::Missing => Ok(Removed::Missing),
        Removed::Done(updated) => {
            let mut children = branch.children.clone();
            children[index] = updated;
            Ok(Removed::Done(branch_node(branch.keys.clone(), children)))
        }
        Removed::Underflow(updated) => rebalance(branch, index, updated, is_root),
    }
}

fn rebalance(
    branch: &Branch,
    index: usize,
    child: Arc<Node>,
    is_root: bool,
) -> Result<Removed, KvError> {
    if branch.children.len() < 2 || branch.children.len() != branch.keys.len() + 1 {
        return Err(KvError::Corrupt);
    }
    let mut keys = branch.keys.clone();
    let mut children = branch.children.clone();
    children[index] = child;
    let side = if index > 0 { Side::Left } else { Side::Right };
    repair(&mut keys, &mut children, index, side)?;
    Ok(pack_branch(keys, children, is_root))
}

fn pack_branch(keys: Vec<Vec<u8>>, children: Vec<Arc<Node>>, is_root: bool) -> Removed {
    let underfull = !is_root && keys.len() < MIN_KEYS;
    let node = branch_node(keys, children);
    if underfull {
        Removed::Underflow(node)
    } else {
        Removed::Done(node)
    }
}

fn repair(
    keys: &mut Vec<Vec<u8>>,
    children: &mut Vec<Arc<Node>>,
    index: usize,
    side: Side,
) -> Result<(), KvError> {
    let (sibling_index, sep_index) = match side {
        Side::Left => (index - 1, index - 1),
        Side::Right => (index + 1, index),
    };
    if sibling_index >= children.len() || sep_index >= keys.len() {
        return Err(KvError::Corrupt);
    }
    let sibling = Arc::clone(&children[sibling_index]);
    let child = Arc::clone(&children[index]);
    let separator = keys[sep_index].clone();
    if key_count(&sibling) > MIN_KEYS {
        let (new_sibling, new_separator, new_child) = rotate(&sibling, separator, &child, side)?;
        children[sibling_index] = new_sibling;
        children[index] = new_child;
        keys[sep_index] = new_separator;
        return Ok(());
    }
    let (left_index, right_index) = match side {
        Side::Left => (sibling_index, index),
        Side::Right => (index, sibling_index),
    };
    let left = Arc::clone(&children[left_index]);
    let right = Arc::clone(&children[right_index]);
    let merged = merge_nodes(&left, &keys[sep_index], &right)?;
    children[left_index] = merged;
    children.remove(right_index);
    keys.remove(sep_index);
    Ok(())
}

fn key_count(node: &Node) -> usize {
    match node {
        Node::Leaf(leaf) => leaf.keys.len(),
        Node::Branch(branch) => branch.keys.len(),
    }
}

type Rotated = (Arc<Node>, Vec<u8>, Arc<Node>);

fn rotate(
    sibling: &Arc<Node>,
    separator: Vec<u8>,
    child: &Arc<Node>,
    side: Side,
) -> Result<Rotated, KvError> {
    match (sibling.as_ref(), child.as_ref(), side) {
        (Node::Leaf(left), Node::Leaf(right), Side::Left) => rotate_leaf_from_left(left, right),
        (Node::Leaf(right), Node::Leaf(left), Side::Right) => {
            let (new_left, new_separator, new_right) = rotate_leaf_from_right(left, right)?;
            Ok((new_right, new_separator, new_left))
        }
        (Node::Branch(left), Node::Branch(right), Side::Left) => {
            rotate_branch_from_left(left, separator, right)
        }
        (Node::Branch(right), Node::Branch(left), Side::Right) => {
            let (new_left, new_separator, new_right) =
                rotate_branch_from_right(left, separator, right)?;
            Ok((new_right, new_separator, new_left))
        }
        _ => Err(KvError::Corrupt),
    }
}

fn rotate_leaf_from_left(left: &Leaf, right: &Leaf) -> Result<Rotated, KvError> {
    if left.keys.is_empty()
        || left.keys.len() != left.values.len()
        || right.keys.len() != right.values.len()
    {
        return Err(KvError::Corrupt);
    }
    let mut left_keys = left.keys.clone();
    let mut left_values = left.values.clone();
    let mut right_keys = right.keys.clone();
    let mut right_values = right.values.clone();
    let Some(key) = left_keys.pop() else {
        return Err(KvError::Corrupt);
    };
    let Some(value) = left_values.pop() else {
        return Err(KvError::Corrupt);
    };
    right_keys.insert(0, key.clone());
    right_values.insert(0, value);
    Ok((
        leaf_node(left_keys, left_values),
        key,
        leaf_node(right_keys, right_values),
    ))
}

fn rotate_leaf_from_right(left: &Leaf, right: &Leaf) -> Result<Rotated, KvError> {
    if right.keys.is_empty()
        || left.keys.len() != left.values.len()
        || right.keys.len() != right.values.len()
    {
        return Err(KvError::Corrupt);
    }
    let mut left_keys = left.keys.clone();
    let mut left_values = left.values.clone();
    let mut right_keys = right.keys.clone();
    let mut right_values = right.values.clone();
    let key = right_keys.remove(0);
    let value = right_values.remove(0);
    left_keys.push(key);
    left_values.push(value);
    let Some(separator) = right_keys.first().cloned() else {
        return Err(KvError::Corrupt);
    };
    Ok((
        leaf_node(left_keys, left_values),
        separator,
        leaf_node(right_keys, right_values),
    ))
}

fn rotate_branch_from_left(
    left: &Branch,
    separator: Vec<u8>,
    right: &Branch,
) -> Result<Rotated, KvError> {
    if left.keys.is_empty()
        || left.children.len() != left.keys.len() + 1
        || right.children.len() != right.keys.len() + 1
    {
        return Err(KvError::Corrupt);
    }
    let mut left_keys = left.keys.clone();
    let mut left_children = left.children.clone();
    let mut right_keys = right.keys.clone();
    let mut right_children = right.children.clone();
    let Some(moved_key) = left_keys.pop() else {
        return Err(KvError::Corrupt);
    };
    let Some(moved_child) = left_children.pop() else {
        return Err(KvError::Corrupt);
    };
    right_keys.insert(0, separator);
    right_children.insert(0, moved_child);
    Ok((
        branch_node(left_keys, left_children),
        moved_key,
        branch_node(right_keys, right_children),
    ))
}

fn rotate_branch_from_right(
    left: &Branch,
    separator: Vec<u8>,
    right: &Branch,
) -> Result<Rotated, KvError> {
    if right.keys.is_empty()
        || left.children.len() != left.keys.len() + 1
        || right.children.len() != right.keys.len() + 1
    {
        return Err(KvError::Corrupt);
    }
    let mut left_keys = left.keys.clone();
    let mut left_children = left.children.clone();
    let mut right_keys = right.keys.clone();
    let mut right_children = right.children.clone();
    let moved_key = right_keys.remove(0);
    let moved_child = right_children.remove(0);
    left_keys.push(separator);
    left_children.push(moved_child);
    Ok((
        branch_node(left_keys, left_children),
        moved_key,
        branch_node(right_keys, right_children),
    ))
}

fn merge_nodes(
    left: &Arc<Node>,
    separator: &[u8],
    right: &Arc<Node>,
) -> Result<Arc<Node>, KvError> {
    match (left.as_ref(), right.as_ref()) {
        (Node::Leaf(left), Node::Leaf(right)) => {
            if left.keys.len() != left.values.len() || right.keys.len() != right.values.len() {
                return Err(KvError::Corrupt);
            }
            let mut keys = left.keys.clone();
            keys.extend(right.keys.iter().cloned());
            let mut values = left.values.clone();
            values.extend(right.values.iter().cloned());
            Ok(leaf_node(keys, values))
        }
        (Node::Branch(left), Node::Branch(right)) => {
            if left.children.len() != left.keys.len() + 1
                || right.children.len() != right.keys.len() + 1
            {
                return Err(KvError::Corrupt);
            }
            let mut keys = left.keys.clone();
            keys.push(separator.to_vec());
            keys.extend(right.keys.iter().cloned());
            let mut children = left.children.clone();
            children.extend(right.children.iter().cloned());
            Ok(branch_node(keys, children))
        }
        _ => Err(KvError::Corrupt),
    }
}

fn descend(stack: &mut Vec<Frame>, node: Arc<Node>, lower: &Bound) {
    match node.as_ref() {
        Node::Leaf(leaf) => {
            let next = lower_index(leaf, lower);
            stack.push(Frame { node, next });
        }
        Node::Branch(branch) => {
            let index = match lower {
                Bound::Unbounded => 0,
                Bound::Included(key) | Bound::Excluded(key) => child_index(&branch.keys, key),
            };
            let Some(child) = branch.children.get(index).cloned() else {
                stack.push(Frame { node, next: 0 });
                return;
            };
            let frame = Frame {
                node,
                next: index + 1,
            };
            stack.push(frame);
            descend(stack, child, lower);
        }
    }
}

fn lower_index(leaf: &Leaf, lower: &Bound) -> usize {
    match lower {
        Bound::Unbounded => 0,
        Bound::Included(key) => leaf
            .keys
            .binary_search_by(|probe| probe.as_slice().cmp(key.as_slice()))
            .unwrap_or_else(|index| index),
        Bound::Excluded(key) => match leaf
            .keys
            .binary_search_by(|probe| probe.as_slice().cmp(key.as_slice()))
        {
            Ok(index) => index + 1,
            Err(index) => index,
        },
    }
}

fn within_upper(key: &[u8], upper: &Bound) -> bool {
    match upper {
        Bound::Unbounded => true,
        Bound::Included(end) => key <= end.as_slice(),
        Bound::Excluded(end) => key < end.as_slice(),
    }
}

fn step(stack: &mut [Frame], upper: &Bound) -> Step {
    let Some(frame) = stack.last() else {
        return Step::Done;
    };
    let node = Arc::clone(&frame.node);
    let next = frame.next;
    match node.as_ref() {
        Node::Leaf(leaf) => {
            if next >= leaf.keys.len() {
                return Step::Pop;
            }
            let key = leaf.keys[next].clone();
            if !within_upper(&key, upper) {
                return Step::Done;
            }
            let value = leaf.values[next].clone();
            if let Some(frame) = stack.last_mut() {
                frame.next = next + 1;
            }
            Step::Yield(key, value)
        }
        Node::Branch(branch) => {
            if next >= branch.children.len() {
                return Step::Pop;
            }
            let Some(child) = branch.children.get(next).cloned() else {
                return Step::Done;
            };
            if let Some(frame) = stack.last_mut() {
                frame.next = next + 1;
            }
            Step::Descend(child)
        }
    }
}

#[cfg(test)]
pub(crate) fn leaf_addresses(node: &Node) -> Vec<usize> {
    let mut out = Vec::new();
    collect_leaves(node, &mut out);
    out
}

#[cfg(test)]
pub(crate) fn leaf_address(node: &Node, key: &[u8]) -> Option<usize> {
    match node {
        Node::Leaf(_) => Some(std::ptr::from_ref(node).addr()),
        Node::Branch(branch) => {
            let index = child_index(&branch.keys, key);
            let child = branch.children.get(index)?;
            leaf_address(child, key)
        }
    }
}

#[cfg(test)]
fn collect_leaves(node: &Node, out: &mut Vec<usize>) {
    match node {
        Node::Leaf(_) => out.push(std::ptr::from_ref(node).addr()),
        Node::Branch(branch) => {
            for child in &branch.children {
                collect_leaves(child, out);
            }
        }
    }
}

#[cfg(test)]
pub(crate) fn assert_valid(node: &Node) -> Result<(), String> {
    validate(node, true)
}

#[cfg(test)]
fn validate(node: &Node, is_root: bool) -> Result<(), String> {
    match node {
        Node::Leaf(leaf) => validate_leaf(leaf, is_root),
        Node::Branch(branch) => validate_branch(branch, is_root),
    }
}

#[cfg(test)]
fn validate_leaf(leaf: &Leaf, is_root: bool) -> Result<(), String> {
    if leaf.keys.len() != leaf.values.len() {
        return Err("leaf key and value lengths differ".to_owned());
    }
    if !increasing(&leaf.keys) {
        return Err("leaf keys are not strictly increasing".to_owned());
    }
    if !is_root && leaf.keys.len() < MIN_KEYS {
        return Err(format!("leaf underflow {}", leaf.keys.len()));
    }
    Ok(())
}

#[cfg(test)]
fn validate_branch(branch: &Branch, is_root: bool) -> Result<(), String> {
    if branch.children.len() != branch.keys.len() + 1 || branch.children.is_empty() {
        return Err("branch arity is wrong".to_owned());
    }
    if !increasing(&branch.keys) {
        return Err("branch separators are not strictly increasing".to_owned());
    }
    if !is_root && branch.keys.len() < MIN_KEYS {
        return Err(format!("branch underflow {}", branch.keys.len()));
    }
    for (index, child) in branch.children.iter().enumerate() {
        validate(child, false)?;
        let Some((min, max)) = subtree_bounds(child) else {
            return Err("empty child under a branch".to_owned());
        };
        if index > 0 {
            let separator = branch
                .keys
                .get(index - 1)
                .ok_or_else(|| "missing left separator".to_owned())?;
            if min.as_slice() < separator.as_slice() {
                return Err("child contains a key below its left separator".to_owned());
            }
        }
        if index < branch.keys.len() {
            let separator = branch
                .keys
                .get(index)
                .ok_or_else(|| "missing right separator".to_owned())?;
            if max.as_slice() >= separator.as_slice() {
                return Err("child contains a key at or above its right separator".to_owned());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
fn increasing(keys: &[Vec<u8>]) -> bool {
    keys.windows(2).all(|pair| pair[0] < pair[1])
}

#[cfg(test)]
fn subtree_bounds(node: &Node) -> Option<(Vec<u8>, Vec<u8>)> {
    match node {
        Node::Leaf(leaf) => Some((leaf.keys.first()?.clone(), leaf.keys.last()?.clone())),
        Node::Branch(branch) => {
            let (min, _) = subtree_bounds(branch.children.first()?)?;
            let (_, max) = subtree_bounds(branch.children.last()?)?;
            Some((min, max))
        }
    }
}
