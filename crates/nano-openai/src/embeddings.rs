//! Batched OpenAI-compatible `/embeddings` client.

use serde_json::{Map, Value, json};

use crate::chat::TokenUsage;
use crate::client::OpenAiClient;
use crate::error::OpenAiError;
use crate::http::{
    MAX_EMBEDDINGS_BODY_BYTES, http_error_from_response, map_reqwest_error, read_bounded_body,
};

/// Default number of input texts sent per `/embeddings` HTTP request.
pub const DEFAULT_EMBEDDING_BATCH_SIZE: usize = 32;

/// Request payload for `POST /embeddings`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EmbeddingsRequest {
    /// Target embedding model identifier.
    pub model: String,
    /// Input strings to embed.
    pub input: Vec<String>,
    /// Optional requested output dimensionality.
    pub dimensions: Option<u32>,
    /// Optional encoding format (for example `"float"`).
    pub encoding_format: Option<String>,
    /// Maximum number of texts sent in a single HTTP request.
    pub batch_size: usize,
}

impl EmbeddingsRequest {
    /// Creates an embeddings request with [`DEFAULT_EMBEDDING_BATCH_SIZE`].
    pub fn new(model: impl Into<String>, input: Vec<String>) -> Self {
        Self {
            model: model.into(),
            input,
            dimensions: None,
            encoding_format: None,
            batch_size: DEFAULT_EMBEDDING_BATCH_SIZE,
        }
    }

    /// Sets the requested output vector dimensions.
    pub const fn with_dimensions(mut self, dimensions: u32) -> Self {
        self.dimensions = Some(dimensions);
        self
    }

    /// Sets the encoding format.
    pub fn with_encoding_format(mut self, encoding_format: impl Into<String>) -> Self {
        self.encoding_format = Some(encoding_format.into());
        self
    }

    /// Overrides the per-request batch size.
    pub const fn with_batch_size(mut self, batch_size: usize) -> Self {
        self.batch_size = batch_size;
        self
    }
}

/// Combined response returned by [`OpenAiClient::embeddings`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EmbeddingsResponse {
    /// Embedding vectors aligned positionally with `req.input`.
    pub embeddings: Vec<Vec<f32>>,
    /// Accumulated token usage summed across all batches.
    pub usage: Option<TokenUsage>,
    /// Model name echoed by the provider when reported.
    pub model: Option<String>,
}

impl OpenAiClient {
    /// Computes embedding vectors for `req.input`, batching automatically by `req.batch_size`.
    ///
    /// Empty input returns immediately without issuing an HTTP request.
    pub async fn embeddings(
        &self,
        req: &EmbeddingsRequest,
    ) -> Result<EmbeddingsResponse, OpenAiError> {
        let model = req.model.trim();
        if model.is_empty() {
            return Err(OpenAiError::InvalidConfig(
                "embeddings model must not be empty".into(),
            ));
        }
        if req.batch_size == 0 {
            return Err(OpenAiError::InvalidConfig(
                "embeddings batch_size must be greater than 0".into(),
            ));
        }
        if req.input.is_empty() {
            return Ok(EmbeddingsResponse::default());
        }

        let mut all_vectors = Vec::with_capacity(req.input.len());
        let mut total_usage: Option<TokenUsage> = None;
        let mut echoed_model: Option<String> = None;

        for batch in req.input.chunks(req.batch_size) {
            let (vectors, usage, resp_model) = self.embed_batch(model, batch, req).await?;
            all_vectors.extend(vectors);
            if let Some(u) = usage {
                match &mut total_usage {
                    Some(acc) => acc.accumulate(&u),
                    None => total_usage = Some(u),
                }
            }
            if echoed_model.is_none() {
                echoed_model = resp_model;
            }
        }

        Ok(EmbeddingsResponse {
            embeddings: all_vectors,
            usage: total_usage,
            model: echoed_model,
        })
    }

    async fn embed_batch(
        &self,
        model: &str,
        batch: &[String],
        req: &EmbeddingsRequest,
    ) -> Result<(Vec<Vec<f32>>, Option<TokenUsage>, Option<String>), OpenAiError> {
        let mut body = Map::new();
        body.insert("model".into(), json!(model));
        body.insert("input".into(), json!(batch));
        if let Some(dimensions) = req.dimensions {
            body.insert("dimensions".into(), json!(dimensions));
        }
        if let Some(format) = &req.encoding_format {
            body.insert("encoding_format".into(), json!(format));
        }

        let mut resp = self
            .http()
            .post(self.config().embeddings_url())
            .timeout(self.config().embeddings_timeout)
            .json(&Value::Object(body))
            .send()
            .await
            .map_err(map_reqwest_error)?;
        if !resp.status().is_success() {
            return Err(http_error_from_response(resp).await);
        }

        let bytes = read_bounded_body(&mut resp, MAX_EMBEDDINGS_BODY_BYTES).await?;
        let payload: Value = serde_json::from_slice(&bytes)
            .map_err(|err| OpenAiError::Decode(format!("invalid embeddings JSON: {err}")))?;

        let data = payload
            .get("data")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                OpenAiError::EmptyResponse("embeddings response is missing `data` array".into())
            })?;

        let mut slots: Vec<Option<Vec<f32>>> = vec![None; batch.len()];
        for (pos, item) in data.iter().enumerate() {
            let index = item
                .get("index")
                .and_then(Value::as_u64)
                .map(|i| {
                    usize::try_from(i)
                        .map_err(|_| OpenAiError::Decode("embedding index overflow".into()))
                })
                .transpose()?
                .unwrap_or(pos);
            if index >= batch.len() {
                return Err(OpenAiError::Decode(format!(
                    "embedding index {index} out of bounds for batch size {}",
                    batch.len()
                )));
            }
            let raw_vec = item
                .get("embedding")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    OpenAiError::Decode(format!("embedding entry {index} is missing vector"))
                })?;
            let mut vec = Vec::with_capacity(raw_vec.len());
            for elem in raw_vec {
                let value = elem.as_f64().ok_or_else(|| {
                    OpenAiError::Decode(format!(
                        "embedding entry {index} contains non-numeric element"
                    ))
                })?;
                vec.push(value as f32);
            }
            slots[index] = Some(vec);
        }

        let mut vectors = Vec::with_capacity(batch.len());
        for (idx, slot) in slots.into_iter().enumerate() {
            match slot {
                Some(vec) => vectors.push(vec),
                None => {
                    return Err(OpenAiError::EmptyResponse(format!(
                        "embeddings response is missing vector for index {idx}"
                    )));
                }
            }
        }

        let usage = payload.get("usage").and_then(TokenUsage::from_json);
        let model = payload
            .get("model")
            .and_then(Value::as_str)
            .map(str::to_owned);
        Ok((vectors, usage, model))
    }
}
