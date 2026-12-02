//! Sentence embeddings from a local ONNX file, run with `tract-onnx`.
//!
//! tract is pure Rust (MIT OR Apache-2.0). It needs no ONNX Runtime library
//! and downloads nothing at build time, so the same build works on aarch64
//! and x86_64 Linux without a native artifact.
//!
//! The graph takes `input_ids`, `attention_mask` and `token_type_ids`
//! (`[batch, sequence]`, `i64`) and returns token states `[batch, sequence,
//! dims]`. One message is one sequence. The vector is the mean of the token
//! states, L2-normalised, which is what `all-MiniLM-L6-v2`'s pooling and
//! normalise modules do.

use std::path::Path;
use std::sync::Arc;

use tract_onnx::prelude::*;

use crate::{EmbedError, EmbeddingLimits, EmbeddingProvider, Passage, ProviderId, ProviderKind};

use super::model_files::{LocalModel, ModelError, read_verified};
use super::wordpiece::WordPiece;
use super::{BodyEmbedder, EmbedderId};

#[cfg(target_arch = "x86_64")]
mod avx2;

type Plan = Arc<TypedRunnableModel>;
const MAX_INPUT_CHARS: usize = 16_384;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Input {
    Ids,
    Mask,
    TokenTypes,
}

/// A loaded local model. Built off the UI thread by the indexer.
pub struct OnnxEmbedder {
    id: EmbedderId,
    plan: Plan,
    inputs: Vec<Input>,
    tokenizer: WordPiece,
    dims: usize,
    max_tokens: usize,
}

impl std::fmt::Debug for OnnxEmbedder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OnnxEmbedder")
            .field("id", &self.id)
            .field("dims", &self.dims)
            .field("max_tokens", &self.max_tokens)
            .finish_non_exhaustive()
    }
}

impl OnnxEmbedder {
    /// Read `model`'s files from `dir`, check them against their pinned
    /// SHA-256, and build the plan. The bytes that are hashed are the bytes
    /// that are loaded. This does not touch the network.
    pub fn load(model: &LocalModel, dir: &Path) -> Result<Self, ModelError> {
        let onnx = read_verified(dir, &model.onnx)?;
        let vocab = read_verified(dir, &model.vocab)?;
        let vocab = String::from_utf8(vocab)
            .map_err(|_| ModelError::Load("vocab.txt is not UTF-8".into()))?;
        Self::from_bytes(model.id, &onnx, &vocab, model.max_tokens)
    }

    fn from_bytes(
        id: EmbedderId,
        onnx: &[u8],
        vocab: &str,
        max_tokens: usize,
    ) -> Result<Self, ModelError> {
        let tokenizer = WordPiece::from_vocab(vocab)
            .ok_or_else(|| ModelError::Load("vocab.txt lacks [CLS], [SEP] or [UNK]".into()))?;
        let load = |err: TractError| ModelError::Load(format!("{err:#}"));
        let graph = tract_onnx::onnx()
            .model_for_read(&mut std::io::Cursor::new(onnx))
            .map_err(load)?;
        let mut inputs = Vec::new();
        for outlet in graph.input_outlets().map_err(load)? {
            inputs.push(match graph.node(outlet.node).name.as_str() {
                "input_ids" => Input::Ids,
                "attention_mask" => Input::Mask,
                "token_type_ids" => Input::TokenTypes,
                other => return Err(ModelError::Load(format!("unexpected input {other:?}"))),
            });
        }
        if !inputs.contains(&Input::Ids) {
            return Err(ModelError::Load("the graph has no input_ids".into()));
        }
        let plan = graph
            .into_optimized()
            .map_err(load)?
            .into_runnable()
            .map_err(load)?;
        let mut embedder = Self {
            id,
            plan,
            inputs,
            tokenizer,
            dims: 0,
            max_tokens: max_tokens.max(2),
        };
        // One run on `[CLS] [SEP]` checks the graph and learns its width.
        let probe = embedder
            .run(&embedder.tokenizer.encode("", 2))
            .map_err(load)?;
        if probe.is_empty() {
            return Err(ModelError::Load("the graph returned no dimensions".into()));
        }
        embedder.dims = probe.len();
        Ok(embedder)
    }

    #[cfg(feature = "test-utils")]
    #[doc(hidden)]
    pub fn testing_executor_threads() -> usize {
        multithread::current_executor_threads()
    }

    /// Matrix kernels selected when tract optimized the graph on this host.
    #[cfg(feature = "test-utils")]
    #[doc(hidden)]
    pub fn testing_matmul_kernels(&self) -> Vec<&str> {
        use tract_onnx::tract_core::ops::matmul::optimized::OptMatMul;

        let mut names: Vec<_> = self
            .plan
            .model()
            .nodes()
            .iter()
            .filter_map(|node| node.op_as::<OptMatMul>())
            .flat_map(|op| op.mmm.iter().map(|kernel| kernel.name()))
            .collect();
        names.sort_unstable();
        names.dedup();
        names
    }

    fn input_tensors(&self, ids: &[i64]) -> TractResult<TVec<TValue>> {
        let len = ids.len();
        self.inputs
            .iter()
            .map(|input| {
                let values = match input {
                    Input::Ids => ids.to_vec(),
                    Input::Mask => vec![1i64; len],
                    Input::TokenTypes => vec![0i64; len],
                };
                Ok(Tensor::from(tract_ndarray::Array2::from_shape_vec((1, len), values)?).into())
            })
            .collect()
    }

    /// Measure the pinned graph alone for the store benchmark. Tokenization,
    /// tensor construction, pooling, and the store remain part of the
    /// end-to-end hybrid measurement.
    #[cfg(feature = "test-utils")]
    #[doc(hidden)]
    pub fn testing_graph_latency(&self, text: &str) -> Result<std::time::Duration, ModelError> {
        let inference = |err: TractError| ModelError::Inference(format!("{err:#}"));
        let ids = self.tokenizer.encode(text, self.max_tokens);
        let tensors = self.input_tensors(&ids).map_err(inference)?;
        let started = std::time::Instant::now();
        let outputs = std::hint::black_box(self.plan.run(tensors).map_err(inference)?);
        let elapsed = started.elapsed();
        drop(outputs);
        Ok(elapsed)
    }

    /// Mean of the token states, before normalisation.
    fn run(&self, ids: &[i64]) -> TractResult<Vec<f32>> {
        let len = ids.len();
        let outputs = self.plan.run(self.input_tensors(ids)?)?;
        let states = outputs
            .first()
            .ok_or_else(|| TractError::msg("the graph has no output"))?
            .to_plain_array_view::<f32>()?;
        let shape = states.shape().to_vec();
        let (tokens, dims) = match shape[..] {
            [1, tokens, dims] if tokens == len && dims > 0 => (tokens, dims),
            _ => {
                return Err(TractError::msg(format!(
                    "expected [1, {len}, dims] token states, got {shape:?}"
                )));
            }
        };
        let mut mean = vec![0f32; dims];
        for token in 0..tokens {
            for (dim, value) in mean.iter_mut().enumerate() {
                *value += states[[0, token, dim]];
            }
        }
        let count = tokens as f32;
        for value in &mut mean {
            *value /= count;
        }
        Ok(mean)
    }
}

impl BodyEmbedder for OnnxEmbedder {
    fn id(&self) -> EmbedderId {
        self.id
    }

    fn dims(&self) -> usize {
        self.dims
    }

    /// A body with no word pieces is the zero vector, like the placeholder.
    /// A graph error is an error, not a vector: the indexer stores nothing
    /// for it and retries the message a bounded number of times.
    fn embed(&self, body: &str) -> Result<Vec<f32>, ModelError> {
        let ids = self.tokenizer.encode(body, self.max_tokens);
        self.embed_ids(&ids)
    }

    fn embed_passages(&self, subject: &str, body: &str) -> Result<Vec<Vec<f32>>, ModelError> {
        let body = super::passages::authored_text(subject, body);
        self.tokenizer
            .encode_passages(subject, &body, self.max_tokens)
            .iter()
            .map(|ids| self.embed_ids(ids))
            .collect()
    }
}

impl OnnxEmbedder {
    fn embed_ids(&self, ids: &[i64]) -> Result<Vec<f32>, ModelError> {
        if ids.len() <= 2 {
            return Ok(vec![0.0; self.dims]);
        }
        let mut values = self
            .run(ids)
            .map_err(|err| ModelError::Inference(format!("{err:#}")))?;
        if values.len() != self.dims {
            return Err(ModelError::Inference(format!(
                "expected {} dimensions, got {}",
                self.dims,
                values.len()
            )));
        }
        super::normalize(&mut values);
        Ok(values)
    }
}

impl EmbeddingProvider for OnnxEmbedder {
    fn identity(&self) -> ProviderId {
        ProviderId {
            kind: ProviderKind::Local,
            model: self.id.model.into(),
            dims: self.dims,
            revision: self.id.version.into(),
        }
    }

    fn limits(&self) -> EmbeddingLimits {
        EmbeddingLimits {
            max_input_tokens: self.max_tokens,
            max_batch: 8,
            max_chars_per_input: MAX_INPUT_CHARS,
        }
    }

    fn embed_batch(&self, passages: &[Passage<'_>]) -> Result<Vec<Vec<f32>>, EmbedError> {
        passages
            .iter()
            .map(|passage| self.embed_query(passage.text))
            .collect()
    }

    fn embed_query(&self, query: &str) -> Result<Vec<f32>, EmbedError> {
        if query.chars().nth(MAX_INPUT_CHARS).is_some() {
            return Err(EmbedError::Rejected { status: None });
        }
        let ids = self.tokenizer.encode(query, self.max_tokens);
        if ids.len() <= 2 {
            return Err(EmbedError::Rejected { status: None });
        }
        let values = self.embed_ids(&ids).map_err(|_| EmbedError::Invalid)?;
        let norm_sq: f32 = values.iter().map(|value| value * value).sum();
        if (norm_sq - 1.0).abs() <= 1e-4 {
            Ok(values)
        } else {
            Err(EmbedError::Invalid)
        }
    }
}

#[cfg(test)]
pub(crate) mod testing {
    //! A tiny ONNX graph with the same inputs and output as MiniLM. Each token
    //! id looks up a row of a small table (`Gather`), so the pooled vector is
    //! the mean of the rows. Tests build it in memory; nothing is downloaded.

    use prost::Message;
    use tract_onnx::pb::{
        AttributeProto, GraphProto, ModelProto, NodeProto, OperatorSetIdProto, TensorProto,
        TensorShapeProto, TypeProto, ValueInfoProto, attribute_proto::AttributeType,
        tensor_proto::DataType, tensor_shape_proto::Dimension, tensor_shape_proto::dimension,
        type_proto,
    };

    pub(crate) const TINY_VOCAB: &str =
        "[PAD]\n[UNK]\n[CLS]\n[SEP]\ninvoice\npay\nmarch\ncalendar\noffsite\nteam\n.\n";
    pub(crate) const TINY_DIMS: usize = 4;

    /// Row `id` of the lookup table.
    pub(crate) fn tiny_row(id: usize) -> [f32; TINY_DIMS] {
        let mut row = [0.0; TINY_DIMS];
        for (dim, value) in row.iter_mut().enumerate() {
            *value = ((id * 7 + dim * 3) % 11) as f32 - 5.0;
        }
        row
    }

    fn value_info(name: &str, elem: DataType, dims: &[&str]) -> ValueInfoProto {
        ValueInfoProto {
            name: name.into(),
            r#type: Some(TypeProto {
                denotation: String::new(),
                value: Some(type_proto::Value::TensorType(type_proto::Tensor {
                    elem_type: elem as i32,
                    shape: Some(TensorShapeProto {
                        dim: dims
                            .iter()
                            .map(|dim| Dimension {
                                denotation: String::new(),
                                value: Some(match dim.parse::<i64>() {
                                    Ok(n) => dimension::Value::DimValue(n),
                                    Err(_) => dimension::Value::DimParam((*dim).into()),
                                }),
                            })
                            .collect(),
                    }),
                })),
            }),
            doc_string: String::new(),
        }
    }

    pub(crate) fn tiny_onnx() -> Vec<u8> {
        tiny_graph(None)
    }

    /// The tiny graph, but it returns states for the first two tokens only.
    /// It loads (the probe is two tokens), and any longer body fails at run
    /// time with a shape error, as a real graph error would.
    pub(crate) fn tiny_onnx_clipped() -> Vec<u8> {
        tiny_graph(Some(2))
    }

    fn ints(name: &str, values: &[i64]) -> TensorProto {
        TensorProto {
            name: name.into(),
            dims: vec![values.len() as i64],
            data_type: DataType::Int64 as i32,
            int64_data: values.to_vec(),
            ..Default::default()
        }
    }

    fn tiny_graph(clip_tokens: Option<i64>) -> Vec<u8> {
        let vocab_len = TINY_VOCAB.lines().count();
        let table: Vec<f32> = (0..vocab_len).flat_map(tiny_row).collect();
        let ids = ["batch_size", "sequence_length"];
        let gathered = if clip_tokens.is_some() {
            "states"
        } else {
            "last_hidden_state"
        };
        let mut node = vec![NodeProto {
            name: "lookup".into(),
            op_type: "Gather".into(),
            input: vec!["table".into(), "input_ids".into()],
            output: vec![gathered.into()],
            attribute: vec![AttributeProto {
                name: "axis".into(),
                r#type: AttributeType::Int as i32,
                i: 0,
                ..Default::default()
            }],
            ..Default::default()
        }];
        let mut initializer = vec![TensorProto {
            name: "table".into(),
            dims: vec![vocab_len as i64, TINY_DIMS as i64],
            data_type: DataType::Float as i32,
            float_data: table,
            ..Default::default()
        }];
        if let Some(tokens) = clip_tokens {
            node.push(NodeProto {
                name: "clip".into(),
                op_type: "Slice".into(),
                input: vec![
                    "states".into(),
                    "starts".into(),
                    "ends".into(),
                    "axes".into(),
                ],
                output: vec!["last_hidden_state".into()],
                ..Default::default()
            });
            initializer.push(ints("starts", &[0]));
            initializer.push(ints("ends", &[tokens]));
            initializer.push(ints("axes", &[1]));
        }
        let graph = GraphProto {
            name: "tiny".into(),
            node,
            initializer,
            input: vec![
                value_info("input_ids", DataType::Int64, &ids),
                value_info("attention_mask", DataType::Int64, &ids),
                value_info("token_type_ids", DataType::Int64, &ids),
            ],
            output: vec![value_info(
                "last_hidden_state",
                DataType::Float,
                &[
                    "batch_size",
                    if clip_tokens.is_some() {
                        "clipped_length"
                    } else {
                        "sequence_length"
                    },
                    "4",
                ],
            )],
            ..Default::default()
        };
        ModelProto {
            ir_version: 8,
            opset_import: vec![OperatorSetIdProto {
                domain: String::new(),
                version: 14,
            }],
            producer_name: "fell-test".into(),
            graph: Some(graph),
            ..Default::default()
        }
        .encode_to_vec()
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;
    use crate::embed::model_files::MINILM_L6_V2_INT8;

    const ID: EmbedderId = EmbedderId {
        model: "tiny-onnx",
        version: "1",
    };

    fn tiny(max_tokens: usize) -> OnnxEmbedder {
        OnnxEmbedder::from_bytes(ID, &tiny_onnx(), TINY_VOCAB, max_tokens).unwrap()
    }

    fn expected(ids: &[usize]) -> Vec<f32> {
        let mut mean = vec![0.0f32; TINY_DIMS];
        for id in ids {
            for (value, row) in mean.iter_mut().zip(tiny_row(*id)) {
                *value += row;
            }
        }
        for value in &mut mean {
            *value /= ids.len() as f32;
        }
        crate::embed::normalize(&mut mean);
        mean
    }

    fn close(left: &[f32], right: &[f32]) -> bool {
        left.len() == right.len() && left.iter().zip(right).all(|(a, b)| (a - b).abs() < 1e-5)
    }

    #[test]
    fn mean_pools_the_token_states_and_normalises() {
        let embedder = tiny(256);
        assert_eq!(embedder.id(), ID);
        assert_eq!(embedder.dims(), TINY_DIMS);
        // [CLS] pay march invoice . [SEP]
        let got = embedder.embed("Pay MARCH invoice.").unwrap();
        assert!(close(&got, &expected(&[2, 5, 6, 4, 10, 3])), "{got:?}");
        let norm: f32 = got.iter().map(|v| v * v).sum();
        assert!((norm.sqrt() - 1.0).abs() < 1e-5);
    }

    #[test]
    fn truncates_at_max_tokens() {
        let embedder = tiny(4);
        // [CLS] team offsite [SEP]; "calendar" is past the limit.
        let got = embedder.embed("team offsite calendar").unwrap();
        assert!(close(&got, &expected(&[2, 9, 8, 3])), "{got:?}");
    }

    #[test]
    fn embeds_only_the_authored_passage_and_subject_of_a_reply() {
        let embedder = tiny(8);
        let quoted = "On Monday, Jo wrote:\n> Pay the invoice now.\n\nTeam offsite.\n-- \nJo";
        let passages = embedder.embed_passages("Calendar", quoted).unwrap();
        assert_eq!(
            passages,
            vec![embedder.embed("Calendar\nTeam offsite.").unwrap()]
        );
    }

    #[test]
    fn local_provider_keeps_the_models_token_window_and_batch_order() {
        let provider = tiny(4);
        assert_eq!(provider.identity().kind, ProviderKind::Local);
        assert_eq!(provider.identity().dims, TINY_DIMS);
        assert_eq!(provider.identity().revision, ID.version);
        assert_eq!(provider.limits().max_input_tokens, 4);
        let passages = [
            Passage {
                text: "team offsite calendar",
            },
            Passage { text: "invoice" },
        ];
        let batch = provider.embed_batch(&passages).unwrap();
        assert!(close(&batch[0], &expected(&[2, 9, 8, 3])));
        assert_eq!(batch[1], provider.embed_query("invoice").unwrap());
        assert!(provider.embed_batch(&[]).unwrap().is_empty());
    }

    #[test]
    fn local_provider_maps_blank_input_and_graph_errors_to_typed_errors() {
        let provider = OnnxEmbedder::from_bytes(ID, &tiny_onnx_clipped(), TINY_VOCAB, 256).unwrap();
        assert_eq!(
            provider.embed_query("\n"),
            Err(EmbedError::Rejected { status: None })
        );
        assert_eq!(
            provider.embed_query("pay the invoice"),
            Err(EmbedError::Invalid)
        );
    }

    #[test]
    fn local_provider_rejects_text_removed_by_tokenization() {
        let provider = tiny(256);
        assert_eq!(
            provider.embed_query("\u{feff}"),
            Err(EmbedError::Rejected { status: None })
        );
        let passages = [Passage { text: "invoice" }, Passage { text: "\u{200b}" }];
        assert_eq!(
            provider.embed_batch(&passages),
            Err(EmbedError::Rejected { status: None })
        );
    }

    #[test]
    fn a_missing_local_install_has_no_provider() {
        assert!(
            crate::embed::load_local_provider(&MINILM_L6_V2_INT8, None)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn an_empty_body_is_the_zero_vector() {
        let embedder = tiny(256);
        assert_eq!(embedder.embed(" \n\t").unwrap(), vec![0.0; TINY_DIMS]);
        assert_eq!(embedder.embed("").unwrap(), vec![0.0; TINY_DIMS]);
    }

    #[test]
    fn a_graph_error_is_an_error_not_a_zero_vector() {
        let embedder = OnnxEmbedder::from_bytes(ID, &tiny_onnx_clipped(), TINY_VOCAB, 256).unwrap();
        let err = embedder.embed("pay the invoice").unwrap_err();
        assert!(matches!(err, ModelError::Inference(_)), "{err}");
        // An empty body is still the zero vector, without running the graph.
        assert_eq!(embedder.embed("").unwrap(), vec![0.0; TINY_DIMS]);
    }

    #[test]
    fn a_graph_that_is_not_onnx_does_not_load() {
        let err = OnnxEmbedder::from_bytes(ID, b"not a model", TINY_VOCAB, 8).unwrap_err();
        assert!(matches!(err, ModelError::Load(_)), "{err}");
        let err = OnnxEmbedder::from_bytes(ID, &tiny_onnx(), "no markers", 8).unwrap_err();
        assert!(matches!(err, ModelError::Load(_)), "{err}");
    }

    /// Manual check against the real pinned weights. Not run in CI and never
    /// downloads: point `FELL_TEST_MODEL_DIR` at a directory that holds the
    /// verified `model.onnx` and `vocab.txt`, then run
    /// `cargo test -p fell-core --release real_minilm -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs the downloaded model; set FELL_TEST_MODEL_DIR"]
    fn real_minilm_ranks_related_mail_higher() {
        let Some(dir) = std::env::var_os("FELL_TEST_MODEL_DIR") else {
            panic!("set FELL_TEST_MODEL_DIR to the model directory");
        };
        let model = MINILM_L6_V2_INT8;
        let start = std::time::Instant::now();
        let embedder = OnnxEmbedder::load(&model, Path::new(&dir)).unwrap();
        eprintln!("load and verify: {:?}", start.elapsed());
        assert_eq!(embedder.dims(), 384);
        let cos = |a: &[f32], b: &[f32]| a.iter().zip(b).map(|(x, y)| x * y).sum::<f32>();
        let invoice = embedder
            .embed("Please pay the March invoice by Friday.")
            .unwrap();
        let due = embedder
            .embed("The invoice for March is due at the end of the week.")
            .unwrap();
        let offsite = embedder
            .embed("Team offsite: calendar invite for next Tuesday.")
            .unwrap();
        assert!(cos(&invoice, &due) > 0.6, "{}", cos(&invoice, &due));
        assert!(cos(&invoice, &due) > cos(&invoice, &offsite) + 0.3);
        let bodies = [
            "Thanks, see you then.".to_string(),
            "Hi all, following up on yesterday's planning meeting. ".repeat(6),
            "Hello team, following up on the quarterly planning meeting. ".repeat(40),
        ];
        for body in &bodies {
            let tokens = embedder.tokenizer.encode(body, model.max_tokens).len();
            let runs = 20;
            let start = std::time::Instant::now();
            for _ in 0..runs {
                std::hint::black_box(embedder.embed(body).unwrap());
            }
            eprintln!(
                "{tokens:>3} tokens: {:?} per message",
                start.elapsed() / runs
            );
        }
    }
}
