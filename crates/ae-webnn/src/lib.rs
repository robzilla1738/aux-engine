#![forbid(unsafe_code)]

//! CPU tensor graph implementing a subset of the W3C Web Neural Network API.
//!
//! Spec: W3C Web Neural Network API §3.4 (tensor shapes and broadcasting),
//! §3.5 (element-wise unary/binary operations), `clamp`, `softmax`,
//! `matmul`, `reshape`, and `transpose` (`MLGraphBuilder` operators). This
//! crate evaluates on the CPU; it does not call `CoreML`, `BNNS`, or `Metal`.

use std::fmt;

/// Largest tensor this graph will evaluate, in elements.
pub const MAX_ELEMENTS: usize = 4096;

/// Largest number of nodes in one graph.
pub const MAX_NODES: usize = 32;

/// Largest tensor rank accepted.
pub const MAX_RANK: usize = 8;

/// A graph or tensor that cannot be evaluated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebnnError {
    /// A tensor was empty or longer than [`MAX_ELEMENTS`].
    Length,
    /// The graph has no room for another node.
    Limit,
    /// A node id does not refer to an earlier node.
    Node,
    /// Tensor shapes or ranks are incompatible.
    Shape,
    /// A value was NaN or infinite.
    NonFinite,
    /// The input list does not match the graph's input nodes.
    Inputs,
    /// An operation parameter (clamp bounds, permutation, shape) is invalid.
    Param,
}

impl fmt::Display for WebnnError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Length => formatter.write_str("tensor length is out of range"),
            Self::Limit => formatter.write_str("WebNN graph node limit exceeded"),
            Self::Node => formatter.write_str("WebNN node id is not in this graph"),
            Self::Shape => formatter.write_str("WebNN tensor shapes are incompatible"),
            Self::NonFinite => formatter.write_str("tensor value is not finite"),
            Self::Inputs => formatter.write_str("WebNN inputs do not match the graph"),
            Self::Param => formatter.write_str("WebNN operation parameter is invalid"),
        }
    }
}

impl std::error::Error for WebnnError {}

/// Owned `f32` tensor with a row-major shape.
#[derive(Debug, Clone, PartialEq)]
pub struct Tensor {
    shape: Vec<usize>,
    data: Vec<f32>,
}

impl Tensor {
    /// Creates a rank-1 tensor after rejecting empty, oversized, and
    /// non-finite values.
    ///
    /// # Errors
    /// Returns [`WebnnError::Length`] or [`WebnnError::NonFinite`].
    pub fn new(data: &[f32]) -> Result<Self, WebnnError> {
        if data.is_empty() {
            return Err(WebnnError::Length);
        }
        Self::from_shape(data, &[data.len()])
    }

    /// Creates a tensor with an explicit shape whose element count must match.
    ///
    /// # Errors
    /// Returns [`WebnnError::Shape`] for an empty shape, zero or oversized
    /// dimension, rank above [`MAX_RANK`], or a shape product that does not
    /// match `data.len()`; [`WebnnError::Length`] for empty data; and
    /// [`WebnnError::NonFinite`] for non-finite samples.
    pub fn from_shape(data: &[f32], shape: &[usize]) -> Result<Self, WebnnError> {
        if shape.is_empty() || shape.len() > MAX_RANK {
            return Err(WebnnError::Shape);
        }
        let mut total = 1_usize;
        for &dimension in shape {
            if dimension == 0 {
                return Err(WebnnError::Shape);
            }
            total = total
                .checked_mul(dimension)
                .filter(|count| *count <= MAX_ELEMENTS)
                .ok_or(WebnnError::Length)?;
        }
        if total == 0 || data.is_empty() {
            return Err(WebnnError::Length);
        }
        if total != data.len() {
            return Err(WebnnError::Shape);
        }
        if data.iter().any(|value| !value.is_finite()) {
            return Err(WebnnError::NonFinite);
        }
        Ok(Self {
            shape: shape.to_vec(),
            data: data.to_vec(),
        })
    }

    /// Element values in row-major order.
    #[must_use]
    pub fn as_slice(&self) -> &[f32] {
        &self.data
    }

    /// Tensor dimensions in row-major order.
    #[must_use]
    pub fn shape(&self) -> &[usize] {
        &self.shape
    }

    /// Tensor rank (number of dimensions).
    #[must_use]
    pub fn rank(&self) -> usize {
        self.shape.len()
    }
}

/// Handle of a node in a [`Graph`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NodeId(usize);

#[derive(Debug)]
enum Op {
    Input,
    Add {
        left: usize,
        right: usize,
    },
    Sub {
        left: usize,
        right: usize,
    },
    Mul {
        left: usize,
        right: usize,
    },
    Div {
        left: usize,
        right: usize,
    },
    Maximum {
        left: usize,
        right: usize,
    },
    Minimum {
        left: usize,
        right: usize,
    },
    Pow {
        left: usize,
        right: usize,
    },
    Abs {
        input: usize,
    },
    Ceil {
        input: usize,
    },
    Floor {
        input: usize,
    },
    Neg {
        input: usize,
    },
    Relu {
        input: usize,
    },
    Sigmoid {
        input: usize,
    },
    Tanh {
        input: usize,
    },
    Softplus {
        input: usize,
    },
    Softsign {
        input: usize,
    },
    HardSwish {
        input: usize,
    },
    Clamp {
        input: usize,
        minimum: f32,
        maximum: f32,
    },
    Softmax {
        input: usize,
    },
    Reshape {
        input: usize,
        shape: Vec<usize>,
    },
    Transpose {
        input: usize,
        permutation: Vec<usize>,
    },
    Matmul {
        left: usize,
        right: usize,
    },
}

/// A straight-line graph of `WebNN` API operations.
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

    /// Element-wise sum of two earlier nodes (bidirectional broadcasting).
    ///
    /// # Errors
    /// Returns [`WebnnError`] when an id is unknown or the graph is full.
    pub fn add(&mut self, left: NodeId, right: NodeId) -> Result<NodeId, WebnnError> {
        self.binary(left, right, |left, right| Op::Add { left, right })
    }

    /// Element-wise difference `left - right` (bidirectional broadcasting).
    ///
    /// # Errors
    /// Returns [`WebnnError`] when an id is unknown or the graph is full.
    pub fn sub(&mut self, left: NodeId, right: NodeId) -> Result<NodeId, WebnnError> {
        self.binary(left, right, |left, right| Op::Sub { left, right })
    }

    /// Element-wise product (bidirectional broadcasting).
    ///
    /// # Errors
    /// Returns [`WebnnError`] when an id is unknown or the graph is full.
    pub fn mul(&mut self, left: NodeId, right: NodeId) -> Result<NodeId, WebnnError> {
        self.binary(left, right, |left, right| Op::Mul { left, right })
    }

    /// Element-wise quotient (bidirectional broadcasting).
    ///
    /// # Errors
    /// Returns [`WebnnError`] when an id is unknown or the graph is full.
    pub fn div(&mut self, left: NodeId, right: NodeId) -> Result<NodeId, WebnnError> {
        self.binary(left, right, |left, right| Op::Div { left, right })
    }

    /// Element-wise maximum (bidirectional broadcasting).
    ///
    /// # Errors
    /// Returns [`WebnnError`] when an id is unknown or the graph is full.
    pub fn maximum(&mut self, left: NodeId, right: NodeId) -> Result<NodeId, WebnnError> {
        self.binary(left, right, |left, right| Op::Maximum { left, right })
    }

    /// Element-wise minimum (bidirectional broadcasting).
    ///
    /// # Errors
    /// Returns [`WebnnError`] when an id is unknown or the graph is full.
    pub fn minimum(&mut self, left: NodeId, right: NodeId) -> Result<NodeId, WebnnError> {
        self.binary(left, right, |left, right| Op::Minimum { left, right })
    }

    /// Element-wise power `left.powf(right)`.
    ///
    /// # Errors
    /// Returns [`WebnnError`] when an id is unknown or the graph is full.
    pub fn pow(&mut self, left: NodeId, right: NodeId) -> Result<NodeId, WebnnError> {
        self.binary(left, right, |left, right| Op::Pow { left, right })
    }

    /// Element-wise absolute value.
    ///
    /// # Errors
    /// Returns [`WebnnError`] when the id is unknown or the graph is full.
    pub fn abs(&mut self, input: NodeId) -> Result<NodeId, WebnnError> {
        self.unary(input, |input| Op::Abs { input })
    }

    /// Element-wise ceiling.
    ///
    /// # Errors
    /// Returns [`WebnnError`] when the id is unknown or the graph is full.
    pub fn ceil(&mut self, input: NodeId) -> Result<NodeId, WebnnError> {
        self.unary(input, |input| Op::Ceil { input })
    }

    /// Element-wise floor.
    ///
    /// # Errors
    /// Returns [`WebnnError`] when the id is unknown or the graph is full.
    pub fn floor(&mut self, input: NodeId) -> Result<NodeId, WebnnError> {
        self.unary(input, |input| Op::Floor { input })
    }

    /// Element-wise negation.
    ///
    /// # Errors
    /// Returns [`WebnnError`] when the id is unknown or the graph is full.
    pub fn neg(&mut self, input: NodeId) -> Result<NodeId, WebnnError> {
        self.unary(input, |input| Op::Neg { input })
    }

    /// Element-wise rectified linear unit `max(0, x)`.
    ///
    /// # Errors
    /// Returns [`WebnnError`] when the id is unknown or the graph is full.
    pub fn relu(&mut self, input: NodeId) -> Result<NodeId, WebnnError> {
        self.unary(input, |input| Op::Relu { input })
    }

    /// Element-wise logistic sigmoid `1 / (1 + exp(-x))`.
    ///
    /// # Errors
    /// Returns [`WebnnError`] when the id is unknown or the graph is full.
    pub fn sigmoid(&mut self, input: NodeId) -> Result<NodeId, WebnnError> {
        self.unary(input, |input| Op::Sigmoid { input })
    }

    /// Element-wise hyperbolic tangent.
    ///
    /// # Errors
    /// Returns [`WebnnError`] when the id is unknown or the graph is full.
    pub fn tanh(&mut self, input: NodeId) -> Result<NodeId, WebnnError> {
        self.unary(input, |input| Op::Tanh { input })
    }

    /// Element-wise softplus `ln(1 + exp(x))`.
    ///
    /// # Errors
    /// Returns [`WebnnError`] when the id is unknown or the graph is full.
    pub fn softplus(&mut self, input: NodeId) -> Result<NodeId, WebnnError> {
        self.unary(input, |input| Op::Softplus { input })
    }

    /// Element-wise softsign `x / (1 + |x|)`.
    ///
    /// # Errors
    /// Returns [`WebnnError`] when the id is unknown or the graph is full.
    pub fn softsign(&mut self, input: NodeId) -> Result<NodeId, WebnnError> {
        self.unary(input, |input| Op::Softsign { input })
    }

    /// Element-wise hard Swish `x * clamp(0, 1, x / 6 + 0.5)`.
    ///
    /// # Errors
    /// Returns [`WebnnError`] when the id is unknown or the graph is full.
    pub fn hard_swish(&mut self, input: NodeId) -> Result<NodeId, WebnnError> {
        self.unary(input, |input| Op::HardSwish { input })
    }

    /// Element-wise clamp to `minimum..=maximum`.
    ///
    /// # Errors
    /// Returns [`WebnnError::Param`] for non-finite bounds or `minimum > maximum`,
    /// and the usual node errors.
    pub fn clamp(
        &mut self,
        input: NodeId,
        minimum: f32,
        maximum: f32,
    ) -> Result<NodeId, WebnnError> {
        if !minimum.is_finite() || !maximum.is_finite() || minimum > maximum {
            return Err(WebnnError::Param);
        }
        self.known(input)?;
        self.push(Op::Clamp {
            input: input.0,
            minimum,
            maximum,
        })
    }

    /// Softmax along the last axis.
    ///
    /// # Errors
    /// Returns [`WebnnError`] when the id is unknown or the graph is full.
    pub fn softmax(&mut self, input: NodeId) -> Result<NodeId, WebnnError> {
        self.unary(input, |input| Op::Softmax { input })
    }

    /// Reshapes an input without copying its values.
    ///
    /// # Errors
    /// Returns [`WebnnError::Param`] for an invalid shape, and the usual node errors.
    pub fn reshape(&mut self, input: NodeId, shape: &[usize]) -> Result<NodeId, WebnnError> {
        validate_shape(shape)?;
        self.known(input)?;
        self.push(Op::Reshape {
            input: input.0,
            shape: shape.to_vec(),
        })
    }

    /// Permutes tensor axes by `permutation` (row-major layout).
    ///
    /// # Errors
    /// Returns [`WebnnError::Param`] for a non-permutation, and the usual node errors.
    pub fn transpose(
        &mut self,
        input: NodeId,
        permutation: &[usize],
    ) -> Result<NodeId, WebnnError> {
        if permutation.is_empty() || permutation.len() > MAX_RANK {
            return Err(WebnnError::Param);
        }
        let mut seen = vec![false; permutation.len()];
        for &axis in permutation {
            if axis >= permutation.len() {
                return Err(WebnnError::Param);
            }
            let slot = seen.get_mut(axis).ok_or(WebnnError::Param)?;
            if *slot {
                return Err(WebnnError::Param);
            }
            *slot = true;
        }
        self.known(input)?;
        self.push(Op::Transpose {
            input: input.0,
            permutation: permutation.to_vec(),
        })
    }

    /// Matrix multiplication of two rank-2 tensors `[M, K] x [K, N]`.
    ///
    /// # Errors
    /// Returns [`WebnnError`] when an id is unknown or the graph is full.
    pub fn matmul(&mut self, left: NodeId, right: NodeId) -> Result<NodeId, WebnnError> {
        self.binary(left, right, |left, right| Op::Matmul { left, right })
    }

    /// Evaluates `output` on the CPU.
    ///
    /// # Errors
    /// Returns [`WebnnError`] for a shape mismatch, non-finite result, invalid
    /// operation parameter, or an input list that does not match the graph's
    /// input nodes.
    #[allow(clippy::too_many_lines)]
    pub fn evaluate(&self, output: NodeId, inputs: &[&Tensor]) -> Result<Tensor, WebnnError> {
        self.known(output)?;
        let mut values: Vec<Option<Tensor>> = vec![None; self.ops.len()];
        let mut input_index = 0_usize;
        for (index, op) in self.ops.iter().enumerate() {
            let produced = match op {
                Op::Input => {
                    let tensor = inputs.get(input_index).ok_or(WebnnError::Inputs)?;
                    input_index += 1;
                    Tensor {
                        shape: tensor.shape.clone(),
                        data: tensor.data.clone(),
                    }
                }
                Op::Add { left, right } => binary(
                    op_stored(&values, *left)?,
                    op_stored(&values, *right)?,
                    |a, b| a + b,
                )?,
                Op::Sub { left, right } => binary(
                    op_stored(&values, *left)?,
                    op_stored(&values, *right)?,
                    |a, b| a - b,
                )?,
                Op::Mul { left, right } => binary(
                    op_stored(&values, *left)?,
                    op_stored(&values, *right)?,
                    |a, b| a * b,
                )?,
                Op::Div { left, right } => binary(
                    op_stored(&values, *left)?,
                    op_stored(&values, *right)?,
                    |a, b| a / b,
                )?,
                Op::Maximum { left, right } => binary(
                    op_stored(&values, *left)?,
                    op_stored(&values, *right)?,
                    f32::max,
                )?,
                Op::Minimum { left, right } => binary(
                    op_stored(&values, *left)?,
                    op_stored(&values, *right)?,
                    f32::min,
                )?,
                Op::Pow { left, right } => binary(
                    op_stored(&values, *left)?,
                    op_stored(&values, *right)?,
                    f32::powf,
                )?,
                Op::Abs { input } => unary(op_stored(&values, *input)?, f32::abs)?,
                Op::Ceil { input } => unary(op_stored(&values, *input)?, f32::ceil)?,
                Op::Floor { input } => unary(op_stored(&values, *input)?, f32::floor)?,
                Op::Neg { input } => unary(op_stored(&values, *input)?, |value| -value)?,
                Op::Relu { input } => unary(op_stored(&values, *input)?, |value| {
                    if value > 0.0 { value } else { 0.0 }
                })?,
                Op::Sigmoid { input } => unary(op_stored(&values, *input)?, sigmoid)?,
                Op::Tanh { input } => unary(op_stored(&values, *input)?, f32::tanh)?,
                Op::Softplus { input } => unary(op_stored(&values, *input)?, softplus)?,
                Op::Softsign { input } => unary(op_stored(&values, *input)?, |value| {
                    value / (1.0 + value.abs())
                })?,
                Op::HardSwish { input } => unary(op_stored(&values, *input)?, hard_swish)?,
                Op::Clamp {
                    input,
                    minimum,
                    maximum,
                } => unary(op_stored(&values, *input)?, |value| {
                    value.clamp(*minimum, *maximum)
                })?,
                Op::Softmax { input } => softmax(op_stored(&values, *input)?)?,
                Op::Reshape { input, shape } => reshape(op_stored(&values, *input)?, shape)?,
                Op::Transpose { input, permutation } => {
                    transpose(op_stored(&values, *input)?, permutation)?
                }
                Op::Matmul { left, right } => {
                    matmul(op_stored(&values, *left)?, op_stored(&values, *right)?)?
                }
            };
            if produced.data.iter().any(|value| !value.is_finite()) {
                return Err(WebnnError::NonFinite);
            }
            let slot = values.get_mut(index).ok_or(WebnnError::Node)?;
            *slot = Some(produced);
        }
        if input_index != inputs.len() {
            return Err(WebnnError::Inputs);
        }
        values
            .get(output.0)
            .and_then(Option::as_ref)
            .cloned()
            .ok_or(WebnnError::Node)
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

    fn binary(
        &mut self,
        left: NodeId,
        right: NodeId,
        make: impl FnOnce(usize, usize) -> Op,
    ) -> Result<NodeId, WebnnError> {
        self.known(left)?;
        self.known(right)?;
        self.push(make(left.0, right.0))
    }

    fn unary(
        &mut self,
        input: NodeId,
        make: impl FnOnce(usize) -> Op,
    ) -> Result<NodeId, WebnnError> {
        self.known(input)?;
        self.push(make(input.0))
    }
}

fn validate_shape(shape: &[usize]) -> Result<usize, WebnnError> {
    if shape.is_empty() || shape.len() > MAX_RANK {
        return Err(WebnnError::Param);
    }
    let mut total = 1_usize;
    for &dimension in shape {
        if dimension == 0 {
            return Err(WebnnError::Param);
        }
        total = total
            .checked_mul(dimension)
            .filter(|count| *count <= MAX_ELEMENTS)
            .ok_or(WebnnError::Length)?;
    }
    Ok(total)
}

fn op_stored(values: &[Option<Tensor>], index: usize) -> Result<&Tensor, WebnnError> {
    values
        .get(index)
        .and_then(Option::as_ref)
        .ok_or(WebnnError::Node)
}

fn broadcast_shape(left: &[usize], right: &[usize]) -> Result<Vec<usize>, WebnnError> {
    let rank = left.len().max(right.len());
    if rank == 0 || rank > MAX_RANK {
        return Err(WebnnError::Shape);
    }
    let mut output = Vec::with_capacity(rank);
    for axis in 0..rank {
        let left_dim = if axis + left.len() >= rank {
            left.get(axis + left.len() - rank).copied().unwrap_or(1)
        } else {
            1
        };
        let right_dim = if axis + right.len() >= rank {
            right.get(axis + right.len() - rank).copied().unwrap_or(1)
        } else {
            1
        };
        let dim = if left_dim == right_dim {
            left_dim
        } else if left_dim == 1 {
            right_dim
        } else if right_dim == 1 {
            left_dim
        } else {
            return Err(WebnnError::Shape);
        };
        output.push(dim);
    }
    Ok(output)
}

fn broadcast_index(output_index: usize, output: &[usize], input: &[usize]) -> usize {
    let mut remainder = output_index;
    let mut input_index = 0_usize;
    let mut input_stride = 1_usize;
    let rank_offset = output.len().saturating_sub(input.len());
    for axis in (0..output.len()).rev() {
        let dimension = output.get(axis).copied().unwrap_or(1);
        let coordinate = if dimension == 0 {
            0
        } else {
            remainder % dimension
        };
        remainder /= dimension.max(1);
        if axis < rank_offset {
            continue;
        }
        let input_axis = axis - rank_offset;
        let input_dim = input.get(input_axis).copied().unwrap_or(1);
        if input_dim != 1 {
            input_index += coordinate * input_stride;
        }
        input_stride *= input_dim;
    }
    input_index
}

fn finish(shape: Vec<usize>, data: Vec<f32>) -> Result<Tensor, WebnnError> {
    if data.iter().any(|value| !value.is_finite()) {
        return Err(WebnnError::NonFinite);
    }
    Ok(Tensor { shape, data })
}

fn unary(input: &Tensor, op: impl Fn(f32) -> f32) -> Result<Tensor, WebnnError> {
    let data: Vec<f32> = input.data.iter().map(|&value| op(value)).collect();
    finish(input.shape.clone(), data)
}

fn binary(
    left: &Tensor,
    right: &Tensor,
    op: impl Fn(f32, f32) -> f32,
) -> Result<Tensor, WebnnError> {
    let shape = broadcast_shape(&left.shape, &right.shape)?;
    let total = shape
        .iter()
        .try_fold(1_usize, |count, &dimension| count.checked_mul(dimension))
        .filter(|count| *count <= MAX_ELEMENTS)
        .ok_or(WebnnError::Length)?;
    let mut data = Vec::new();
    data.try_reserve_exact(total)
        .map_err(|_| WebnnError::Length)?;
    for index in 0..total {
        let left_index = broadcast_index(index, &shape, &left.shape);
        let right_index = broadcast_index(index, &shape, &right.shape);
        let left_value = left
            .data
            .get(left_index)
            .copied()
            .ok_or(WebnnError::Shape)?;
        let right_value = right
            .data
            .get(right_index)
            .copied()
            .ok_or(WebnnError::Shape)?;
        data.push(op(left_value, right_value));
    }
    finish(shape, data)
}

fn sigmoid(value: f32) -> f32 {
    if value >= 0.0 {
        1.0 / (1.0 + (-value).exp())
    } else {
        let exponential = value.exp();
        exponential / (1.0 + exponential)
    }
}

fn softplus(value: f32) -> f32 {
    if value > 20.0 {
        value
    } else {
        value.exp().ln_1p()
    }
}

fn hard_swish(value: f32) -> f32 {
    if value <= -3.0 {
        0.0
    } else if value >= 3.0 {
        value
    } else {
        value * (value / 6.0 + 0.5)
    }
}

fn softmax(input: &Tensor) -> Result<Tensor, WebnnError> {
    let last = *input.shape.last().ok_or(WebnnError::Shape)?;
    if last == 0 || !input.data.len().is_multiple_of(last) {
        return Err(WebnnError::Shape);
    }
    let mut data = input.data.clone();
    for group in data.chunks_exact_mut(last) {
        let mut maximum = f32::NEG_INFINITY;
        for &value in group.iter() {
            if value > maximum {
                maximum = value;
            }
        }
        let mut sum = 0.0_f32;
        for value in group.iter_mut() {
            *value = (*value - maximum).exp();
            sum += *value;
        }
        if sum == 0.0 || !sum.is_finite() {
            return Err(WebnnError::NonFinite);
        }
        for value in group.iter_mut() {
            *value /= sum;
        }
    }
    finish(input.shape.clone(), data)
}

fn reshape(input: &Tensor, shape: &[usize]) -> Result<Tensor, WebnnError> {
    let total = validate_shape(shape)?;
    if total != input.data.len() {
        return Err(WebnnError::Shape);
    }
    Ok(Tensor {
        shape: shape.to_vec(),
        data: input.data.clone(),
    })
}

fn transpose(input: &Tensor, permutation: &[usize]) -> Result<Tensor, WebnnError> {
    let shape = &input.shape;
    if permutation.len() != shape.len() {
        return Err(WebnnError::Param);
    }
    let mut seen = vec![false; shape.len()];
    for &axis in permutation {
        if axis >= shape.len() {
            return Err(WebnnError::Param);
        }
        let slot = seen.get_mut(axis).ok_or(WebnnError::Param)?;
        if *slot {
            return Err(WebnnError::Param);
        }
        *slot = true;
    }
    let output_shape: Vec<usize> = permutation
        .iter()
        .map(|&axis| shape.get(axis).copied().unwrap_or(1))
        .collect();
    let total = input.data.len();
    if total == 0 {
        return Err(WebnnError::Shape);
    }
    let mut input_strides = vec![1_usize; shape.len()];
    for axis in (0..shape.len().saturating_sub(1)).rev() {
        let next = input_strides.get(axis + 1).copied().unwrap_or(1);
        let dimension = shape.get(axis + 1).copied().unwrap_or(1);
        if let Some(slot) = input_strides.get_mut(axis) {
            *slot = next.saturating_mul(dimension);
        }
    }
    let mut data = Vec::new();
    data.try_reserve_exact(total)
        .map_err(|_| WebnnError::Length)?;
    for output_index in 0..total {
        let mut remainder = output_index;
        let mut input_index = 0_usize;
        for output_axis in (0..output_shape.len()).rev() {
            let dimension = output_shape.get(output_axis).copied().unwrap_or(1).max(1);
            let coordinate = remainder % dimension;
            remainder /= dimension;
            let source_axis = permutation.get(output_axis).copied().unwrap_or(0);
            let stride = input_strides.get(source_axis).copied().unwrap_or(1);
            input_index = input_index.saturating_add(coordinate.saturating_mul(stride));
        }
        let value = input
            .data
            .get(input_index)
            .copied()
            .ok_or(WebnnError::Shape)?;
        data.push(value);
    }
    finish(output_shape, data)
}

fn matmul(left: &Tensor, right: &Tensor) -> Result<Tensor, WebnnError> {
    if left.shape.len() != 2 || right.shape.len() != 2 {
        return Err(WebnnError::Shape);
    }
    let (rows, shared) = (left.shape[0], left.shape[1]);
    let (shared_right, columns) = (right.shape[0], right.shape[1]);
    if shared != shared_right {
        return Err(WebnnError::Shape);
    }
    let total = rows
        .checked_mul(columns)
        .filter(|count| *count <= MAX_ELEMENTS)
        .ok_or(WebnnError::Length)?;
    let mut data = Vec::new();
    data.try_reserve_exact(total)
        .map_err(|_| WebnnError::Length)?;
    for row in 0..rows {
        for column in 0..columns {
            let mut sum = 0.0_f32;
            for inner in 0..shared {
                let left_value = left
                    .data
                    .get(row * shared + inner)
                    .copied()
                    .ok_or(WebnnError::Shape)?;
                let right_value = right
                    .data
                    .get(inner * columns + column)
                    .copied()
                    .ok_or(WebnnError::Shape)?;
                sum += left_value * right_value;
            }
            data.push(sum);
        }
    }
    finish(vec![rows, columns], data)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(left: f32, right: f32, tolerance: f32) -> bool {
        (left - right).abs() <= tolerance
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
        assert_eq!(output.shape(), &[3]);
        let bits: Vec<u32> = output
            .as_slice()
            .iter()
            .copied()
            .map(f32::to_bits)
            .collect();
        let expected: Vec<u32> = [1.5_f32, 0.0, 0.0]
            .iter()
            .copied()
            .map(f32::to_bits)
            .collect();
        assert_eq!(bits, expected);
        Ok(())
    }

    #[test]
    fn broadcasts_elementwise_ops_and_rejects_incompatible_shapes() -> Result<(), WebnnError> {
        let mut graph = Graph::new();
        let left = graph.input()?;
        let right = graph.input()?;
        let sum = graph.add(left, right)?;
        let product = graph.mul(left, right)?;
        let maximum = graph.maximum(left, right)?;
        let minimum = graph.minimum(left, right)?;
        let lhs = Tensor::from_shape(&[1.0, 2.0, 3.0, 4.0], &[2, 2])?;
        let rhs = Tensor::from_shape(&[10.0, 20.0], &[2])?;
        let added = graph.evaluate(sum, &[&lhs, &rhs])?;
        assert_eq!(added.shape(), &[2, 2]);
        assert_eq!(added.as_slice(), &[11.0, 22.0, 13.0, 24.0]);
        let multiplied = graph.evaluate(product, &[&lhs, &rhs])?;
        assert_eq!(multiplied.as_slice(), &[10.0, 40.0, 30.0, 80.0]);
        let maxed = graph.evaluate(maximum, &[&lhs, &rhs])?;
        assert_eq!(maxed.as_slice(), &[10.0, 20.0, 10.0, 20.0]);
        let minned = graph.evaluate(minimum, &[&lhs, &rhs])?;
        assert_eq!(minned.as_slice(), &[1.0, 2.0, 3.0, 4.0]);

        let bad = Tensor::new(&[1.0, 2.0, 3.0])?;
        assert_eq!(graph.evaluate(sum, &[&lhs, &bad]), Err(WebnnError::Shape));
        assert_eq!(Tensor::new(&[]), Err(WebnnError::Length));
        assert_eq!(
            Tensor::from_shape(&[1.0, 2.0], &[3]),
            Err(WebnnError::Shape)
        );
        Ok(())
    }

    #[test]
    fn unary_ops_clamp_and_division_by_zero() -> Result<(), WebnnError> {
        let mut graph = Graph::new();
        let input = graph.input()?;
        let abs = graph.abs(input)?;
        let ceil = graph.ceil(input)?;
        let floor = graph.floor(input)?;
        let neg = graph.neg(input)?;
        let sigmoid = graph.sigmoid(input)?;
        let tanh = graph.tanh(input)?;
        let softplus = graph.softplus(input)?;
        let softsign = graph.softsign(input)?;
        let swish = graph.hard_swish(input)?;
        let clamped = graph.clamp(input, -1.0, 1.0)?;
        let data = Tensor::new(&[-0.5, 0.0, 2.0])?;
        assert_eq!(graph.evaluate(abs, &[&data])?.as_slice(), &[0.5, 0.0, 2.0]);
        assert_eq!(
            graph.evaluate(ceil, &[&data])?.as_slice(),
            &[-0.0, 0.0, 2.0]
        );
        assert_eq!(
            graph.evaluate(floor, &[&data])?.as_slice(),
            &[-1.0, 0.0, 2.0]
        );
        assert_eq!(
            graph.evaluate(neg, &[&data])?.as_slice(),
            &[0.5, -0.0, -2.0]
        );
        let sig = graph.evaluate(sigmoid, &[&data])?;
        assert!(approx(sig.as_slice()[0], 0.377_540_6, 1e-6));
        assert!(approx(sig.as_slice()[1], 0.5, 1e-6));
        let tanh_out = graph.evaluate(tanh, &[&data])?;
        assert!(approx(tanh_out.as_slice()[0], -0.462_117_2, 1e-6));
        let plus = graph.evaluate(softplus, &[&data])?;
        assert!(approx(plus.as_slice()[1], std::f32::consts::LN_2, 1e-6));
        let sign = graph.evaluate(softsign, &[&data])?;
        assert!(approx(sign.as_slice()[2], 2.0 / 3.0, 1e-6));
        let swish_out = graph.evaluate(swish, &[&data])?;
        let swish_values = swish_out.as_slice();
        assert!(approx(swish_values[0], -0.208_333_33, 1e-6));
        assert!(approx(swish_values[1], 0.0, 1e-6));
        assert!(approx(swish_values[2], 5.0 / 3.0, 1e-6));
        assert_eq!(
            graph.evaluate(clamped, &[&data])?.as_slice(),
            &[-0.5, 0.0, 1.0]
        );

        let mut divide = Graph::new();
        let left = divide.input()?;
        let right = divide.input()?;
        let quotient = divide.div(left, right)?;
        let one = Tensor::new(&[1.0])?;
        let zero = Tensor::new(&[0.0])?;
        assert_eq!(
            divide.evaluate(quotient, &[&one, &zero]),
            Err(WebnnError::NonFinite)
        );
        assert_eq!(divide.clamp(left, 2.0, 1.0), Err(WebnnError::Param));
        Ok(())
    }

    #[test]
    fn softmax_is_stable_and_normalized_on_last_axis() -> Result<(), WebnnError> {
        let mut graph = Graph::new();
        let input = graph.input()?;
        let softmax = graph.softmax(input)?;
        let data = Tensor::from_shape(&[1000.0, 1000.0, 1.0, 2.0], &[2, 2])?;
        let output = graph.evaluate(softmax, &[&data])?;
        assert_eq!(output.shape(), &[2, 2]);
        let values = output.as_slice();
        assert!(approx(values[0], 0.5, 1e-6));
        assert!(approx(values[1], 0.5, 1e-6));
        assert!(approx(values[2] + values[3], 1.0, 1e-6));
        assert!(values[2] < values[3]);
        Ok(())
    }

    #[test]
    fn matmul_reshape_and_transpose_shapes() -> Result<(), WebnnError> {
        let mut graph = Graph::new();
        let left = graph.input()?;
        let right = graph.input()?;
        let product = graph.matmul(left, right)?;
        let lhs = Tensor::from_shape(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0], &[2, 3])?;
        let rhs = Tensor::from_shape(&[7.0, 8.0, 9.0, 10.0, 11.0, 12.0], &[3, 2])?;
        let out = graph.evaluate(product, &[&lhs, &rhs])?;
        assert_eq!(out.shape(), &[2, 2]);
        assert_eq!(out.as_slice(), &[58.0, 64.0, 139.0, 154.0]);

        let mut shapes = Graph::new();
        let input = shapes.input()?;
        let reshaped = shapes.reshape(input, &[3, 2])?;
        let transposed = shapes.transpose(reshaped, &[1, 0])?;
        let vector = Tensor::from_shape(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0], &[2, 3])?;
        let r = shapes.evaluate(reshaped, &[&vector])?;
        assert_eq!(r.shape(), &[3, 2]);
        assert_eq!(r.as_slice(), &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
        let t = shapes.evaluate(transposed, &[&vector])?;
        assert_eq!(t.shape(), &[2, 3]);
        assert_eq!(t.as_slice(), &[1.0, 3.0, 5.0, 2.0, 4.0, 6.0]);

        let mut bad_perm = Graph::new();
        let bad_input = bad_perm.input()?;
        assert_eq!(
            bad_perm.transpose(bad_input, &[0, 0]),
            Err(WebnnError::Param)
        );
        assert_eq!(
            bad_perm.transpose(bad_input, &[0, 2]),
            Err(WebnnError::Param)
        );
        let bad_permutation = bad_perm.transpose(bad_input, &[0])?;
        assert_eq!(
            bad_perm.evaluate(bad_permutation, &[&vector]),
            Err(WebnnError::Param)
        );
        let mut bad_reshape_graph = Graph::new();
        let bad_input = bad_reshape_graph.input()?;
        let bad_reshape = bad_reshape_graph.reshape(bad_input, &[4, 2])?;
        assert_eq!(
            bad_reshape_graph.evaluate(bad_reshape, &[&vector]),
            Err(WebnnError::Shape)
        );
        Ok(())
    }

    #[test]
    fn enforces_node_and_input_limits() -> Result<(), WebnnError> {
        let mut graph = Graph::new();
        let input = graph.input()?;
        let mut current = input;
        for _ in 0..(MAX_NODES - 1) {
            current = graph.relu(current)?;
        }
        assert_eq!(graph.relu(current), Err(WebnnError::Limit));

        let mut small = Graph::new();
        let value = small.input()?;
        let tensor = Tensor::new(&[1.0])?;
        assert_eq!(small.evaluate(value, &[]), Err(WebnnError::Inputs));
        assert_eq!(
            small.evaluate(NodeId(99), &[&tensor]),
            Err(WebnnError::Node)
        );
        assert_eq!(
            Tensor::from_shape(&[1.0], &[1, 1, 1, 1, 1, 1, 1, 1, 1]),
            Err(WebnnError::Shape)
        );
        Ok(())
    }
}
