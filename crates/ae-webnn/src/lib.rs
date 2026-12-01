#![forbid(unsafe_code)]

//! CPU element-wise `add` and `relu` for small `f32` tensors.
//!
//! Spec: W3C Web Neural Network API, element-wise binary add and relu.
//! This crate is CPU only. It does not call `CoreML`, BNNS, or Metal.

use std::fmt;

/// Largest tensor this graph will evaluate, in elements.
pub const MAX_ELEMENTS: usize = 4096;

/// Largest number of nodes in one graph.
pub const MAX_NODES: usize = 32;

/// A graph or tensor that cannot be evaluated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebnnError {
    /// A tensor was empty or longer than [`MAX_ELEMENTS`].
    Length,
    /// The graph has no room for another node.
    Limit,
    /// A node id does not refer to an earlier node.
    Node,
    /// Two add inputs have different lengths.
    Shape,
    /// A value was NaN or infinite.
    NonFinite,
    /// The input list does not match the graph's input nodes.
    Inputs,
}

impl fmt::Display for WebnnError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Length => formatter.write_str("tensor length is out of range"),
            Self::Limit => formatter.write_str("WebNN graph node limit exceeded"),
            Self::Node => formatter.write_str("WebNN node id is not in this graph"),
            Self::Shape => formatter.write_str("WebNN add inputs differ in length"),
            Self::NonFinite => formatter.write_str("tensor value is not finite"),
            Self::Inputs => formatter.write_str("WebNN inputs do not match the graph"),
        }
    }
}

impl std::error::Error for WebnnError {}

/// Owned rank-1 `f32` tensor.
#[derive(Debug, Clone, PartialEq)]
pub struct Tensor {
    data: Vec<f32>,
}

impl Tensor {
    /// Copies `data` after rejecting empty, oversized, and non-finite values.
    ///
    /// # Errors
    /// Returns [`WebnnError::Length`] or [`WebnnError::NonFinite`].
    pub fn new(data: &[f32]) -> Result<Self, WebnnError> {
        if data.is_empty() || data.len() > MAX_ELEMENTS {
            return Err(WebnnError::Length);
        }
        if data.iter().any(|value| !value.is_finite()) {
            return Err(WebnnError::NonFinite);
        }
        Ok(Self {
            data: data.to_vec(),
        })
    }

    /// Element values in order.
    #[must_use]
    pub fn as_slice(&self) -> &[f32] {
        &self.data
    }
}

/// Handle of a node in a [`Graph`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NodeId(usize);

#[derive(Debug)]
enum Op {
    Input,
    Add { left: usize, right: usize },
    Relu { input: usize },
}

/// A straight-line graph of inputs, element-wise adds, and relus.
#[derive(Debug, Default)]
pub struct Graph {
    ops: Vec<Op>,
}

impl Graph {
    /// Empty graph.
    #[must_use]
    pub fn new() -> Self {
        Self { ops: Vec::new() }
    }

    /// Appends an input node. Inputs are supplied to [`Graph::evaluate`] in order.
    ///
    /// # Errors
    /// Returns [`WebnnError::Limit`] when the graph is full.
    pub fn input(&mut self) -> Result<NodeId, WebnnError> {
        self.push(Op::Input)
    }

    /// Element-wise sum of two earlier nodes.
    ///
    /// # Errors
    /// Returns [`WebnnError`] when an id is unknown or the graph is full.
    pub fn add(&mut self, left: NodeId, right: NodeId) -> Result<NodeId, WebnnError> {
        self.known(left)?;
        self.known(right)?;
        self.push(Op::Add {
            left: left.0,
            right: right.0,
        })
    }

    /// Element-wise rectified linear unit of an earlier node.
    ///
    /// # Errors
    /// Returns [`WebnnError`] when the id is unknown or the graph is full.
    pub fn relu(&mut self, input: NodeId) -> Result<NodeId, WebnnError> {
        self.known(input)?;
        self.push(Op::Relu { input: input.0 })
    }

    /// Evaluates `output` on the CPU.
    ///
    /// # Errors
    /// Returns [`WebnnError`] for a shape mismatch, non-finite result, or input list
    /// that does not match the graph's input nodes.
    pub fn evaluate(&self, output: NodeId, inputs: &[&Tensor]) -> Result<Tensor, WebnnError> {
        self.known(output)?;
        let mut values = vec![None; self.ops.len()];
        let mut input_index = 0_usize;
        for (index, op) in self.ops.iter().enumerate() {
            let produced = match op {
                Op::Input => {
                    let tensor = inputs.get(input_index).ok_or(WebnnError::Inputs)?;
                    input_index += 1;
                    tensor.as_slice().to_vec()
                }
                Op::Add { left, right } => {
                    add_slices(stored(&values, *left)?, stored(&values, *right)?)?
                }
                Op::Relu { input } => relu_slice(stored(&values, *input)?),
            };
            if produced.iter().any(|value| !value.is_finite()) {
                return Err(WebnnError::NonFinite);
            }
            let slot = values.get_mut(index).ok_or(WebnnError::Node)?;
            *slot = Some(produced);
        }
        if input_index != inputs.len() {
            return Err(WebnnError::Inputs);
        }
        let data = values
            .get(output.0)
            .and_then(Option::as_ref)
            .ok_or(WebnnError::Node)?
            .clone();
        Ok(Tensor { data })
    }

    fn push(&mut self, op: Op) -> Result<NodeId, WebnnError> {
        if self.ops.len() >= MAX_NODES {
            return Err(WebnnError::Limit);
        }
        let id = NodeId(self.ops.len());
        self.ops.push(op);
        Ok(id)
    }

    fn known(&self, id: NodeId) -> Result<(), WebnnError> {
        if id.0 < self.ops.len() {
            Ok(())
        } else {
            Err(WebnnError::Node)
        }
    }
}

fn stored(values: &[Option<Vec<f32>>], index: usize) -> Result<Vec<f32>, WebnnError> {
    values
        .get(index)
        .and_then(Option::as_ref)
        .cloned()
        .ok_or(WebnnError::Node)
}

fn add_slices(left: Vec<f32>, right: Vec<f32>) -> Result<Vec<f32>, WebnnError> {
    if left.len() != right.len() {
        return Err(WebnnError::Shape);
    }
    Ok(left
        .into_iter()
        .zip(right)
        .map(|(lhs, rhs)| lhs + rhs)
        .collect())
}

fn relu_slice(values: Vec<f32>) -> Vec<f32> {
    values
        .into_iter()
        .map(|value| if value > 0.0 { value } else { 0.0 })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bits(values: &[f32]) -> Vec<u32> {
        values.iter().copied().map(f32::to_bits).collect()
    }

    #[test]
    fn adds_then_applies_relu() -> Result<(), WebnnError> {
        let mut graph = Graph::new();
        let left = graph.input()?;
        let right = graph.input()?;
        let sum = graph.add(left, right)?;
        let activated = graph.relu(sum)?;
        let lhs = Tensor::new(&[1.0, -2.0, 0.5])?;
        let rhs = Tensor::new(&[0.5, 1.0, -1.0])?;
        let output = graph.evaluate(activated, &[&lhs, &rhs])?;
        assert_eq!(bits(output.as_slice()), bits(&[1.5, 0.0, 0.0]));
        Ok(())
    }

    #[test]
    fn rejects_shape_mismatch() -> Result<(), WebnnError> {
        let mut graph = Graph::new();
        let left = graph.input()?;
        let right = graph.input()?;
        let sum = graph.add(left, right)?;
        let lhs = Tensor::new(&[1.0, 2.0])?;
        let rhs = Tensor::new(&[1.0])?;
        assert_eq!(graph.evaluate(sum, &[&lhs, &rhs]), Err(WebnnError::Shape));
        assert_eq!(Tensor::new(&[]), Err(WebnnError::Length));
        Ok(())
    }
}
