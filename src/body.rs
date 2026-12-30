use crate::config::GenerationDefaults;
use crate::error::ApiError;
use crate::json_stream::{JsonTokenSink, JsonTokenizer};
use crate::shutdown::{ShutdownPhase, shutting_down_error, wait_for_forced};
use crate::transform::JsonModelRewriter;
use axum::body::Body;
use bytes::Bytes;
use futures_util::StreamExt;
use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime};
use tempfile::TempPath;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::sync::watch;

/// Request bodies up to this size stay in memory; larger bodies are spooled
/// to a private temporary file.
pub const INLINE_BODY_LIMIT: usize = 256 * 1024;
const SPOOL_PREFIX: &str = "freeside-body-p";

#[derive(Debug, Clone, Default)]
pub struct RequestScan {
    pub model: Option<String>,
    pub stream: bool,
    /// Estimated prompt tokens (characters / 4) from the prompt text fields in the
    /// body. This is only a heuristic for the prefill display of active
    /// streaming requests; the exact value comes with the upstream's `usage`.
    /// No prompt content is stored.
    pub estimated_prompt_tokens: Option<u64>,
    model_string_count: usize,
    model_string_raw_len: u64,
}

impl RequestScan {
    /// Byte length after replacing every top-level `"model"` string value
    /// (including quotes) with a JSON string of `replacement_json_len` bytes.
    pub fn rewritten_len(&self, original_len: usize, replacement_json_len: usize) -> Option<usize> {
        if self.model_string_count == 0 {
            return None;
        }
        let removed = usize::try_from(self.model_string_raw_len).ok()?;
        if removed > original_len {
            return None;
        }
        let added = self.model_string_count.checked_mul(replacement_json_len)?;
        original_len.checked_sub(removed)?.checked_add(added)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TopKey {
    Other,
    Model,
    Stream,
}

struct RequestScanSink {
    top_key: TopKey,
    /// Last key seen at any depth, used for prompt counting.
    last_key: Option<String>,
    model: Option<String>,
    stream: bool,
    model_string_count: usize,
    model_string_raw_len: u64,
    prompt_chars: u64,
    /// Container depths of arrays under prompt keys (`"prompt": [...]`);
    /// their string elements count without their own keys.
    prompt_arrays: Vec<usize>,
    container_depth: usize,
    root_object: bool,
}

impl Default for RequestScanSink {
    fn default() -> Self {
        Self {
            top_key: TopKey::Other,
            last_key: None,
            model: None,
            stream: false,
            model_string_count: 0,
            model_string_raw_len: 0,
            prompt_chars: 0,
            prompt_arrays: Vec::new(),
            container_depth: 0,
            root_object: false,
        }
    }
}

/// Keys whose string values contain prompt context (chat `content`,
/// legacy `prompt`, Responses `input`/`instructions`, content parts).
/// Deliberate allowlist: parameters, tool definitions, and metadata do not count
/// (the estimate is a lower bound, not a tokenizer).
const PROMPT_KEYS: &[&str] = &[
    "content",
    "text",
    "prompt",
    "input",
    "input_text",
    "instructions",
];

impl RequestScanSink {
    fn take_top_key(&mut self) -> TopKey {
        std::mem::replace(&mut self.top_key, TopKey::Other)
    }

    fn take_last_key(&mut self) -> Option<String> {
        self.last_key.take()
    }

    fn end_container(&mut self) {
        if self.prompt_arrays.last() == Some(&self.container_depth) {
            self.prompt_arrays.pop();
        }
        self.container_depth = self.container_depth.saturating_sub(1);
    }

    fn finish(self, valid: bool) -> RequestScan {
        if !valid || !self.root_object {
            return RequestScan::default();
        }
        let model = self.model.filter(|m| !m.trim().is_empty());
        let model_present = model.is_some();
        let stream = if model_present { self.stream } else { false };
        // ~4 characters per token (common heuristic for English/German
        // prose); round up so short prompts do not fall to 0.
        let estimated_prompt_tokens = if self.prompt_chars > 0 {
            Some(self.prompt_chars.div_ceil(4))
        } else {
            None
        };
        RequestScan {
            model,
            stream,
            estimated_prompt_tokens,
            model_string_count: self.model_string_count,
            model_string_raw_len: self.model_string_raw_len,
        }
    }
}

impl JsonTokenSink for RequestScanSink {
    fn on_object_start(&mut self, depth: usize) {
        self.container_depth += 1;
        self.last_key = None;
        if depth == 0 {
            self.root_object = true;
        } else if depth == 1 {
            match self.take_top_key() {
                TopKey::Model => self.model = None,
                TopKey::Stream => self.stream = false,
                TopKey::Other => {}
            }
        }
    }

    fn on_object_end(&mut self) {
        self.end_container();
    }

    fn on_array_start(&mut self, depth: usize) {
        let under_prompt = self
            .last_key
            .as_deref()
            .is_some_and(|k| PROMPT_KEYS.contains(&k));
        self.container_depth += 1;
        if under_prompt {
            self.prompt_arrays.push(self.container_depth);
        }
        self.last_key = None;
        if depth == 0 {
            self.root_object = false;
        } else if depth == 1 {
            match self.take_top_key() {
                TopKey::Model => self.model = None,
                TopKey::Stream => self.stream = false,
                TopKey::Other => {}
            }
        }
    }

    fn on_array_end(&mut self) {
        self.end_container();
    }

    fn on_key(&mut self, depth: usize, key: &str, overflow: bool) {
        self.last_key = (!overflow).then(|| key.to_string());
        if depth == 1 {
            self.top_key = if overflow {
                TopKey::Other
            } else {
                match key {
                    "model" => TopKey::Model,
                    "stream" => TopKey::Stream,
                    _ => TopKey::Other,
                }
            };
        }
    }

    fn on_string(&mut self, depth: usize, value: &str, overflow: bool, raw_len: u64) {
        // Prompt estimate: count decoded characters; for overlong
        // (truncated) captures, fall back to the raw length
        // (subtract quotation marks; escapes slightly overestimate).
        let under_prompt_key = self
            .take_last_key()
            .is_some_and(|key| PROMPT_KEYS.contains(&key.as_str()));
        if under_prompt_key || self.prompt_arrays.contains(&depth) {
            let chars = if overflow {
                raw_len.saturating_sub(2)
            } else {
                value.chars().count() as u64
            };
            self.prompt_chars = self.prompt_chars.saturating_add(chars);
        }
        if depth != 1 {
            return;
        }
        match self.take_top_key() {
            TopKey::Model => {
                self.model_string_count += 1;
                self.model_string_raw_len = self.model_string_raw_len.saturating_add(raw_len);
                self.model = if overflow {
                    None
                } else {
                    Some(value.to_string())
                };
            }
            TopKey::Stream => self.stream = false,
            TopKey::Other => {}
        }
    }

    fn on_number(&mut self, depth: usize, _raw: &str, _overflow: bool) {
        self.last_key = None;
        if depth == 1 {
            match self.take_top_key() {
                TopKey::Model => self.model = None,
                TopKey::Stream => self.stream = false,
                TopKey::Other => {}
            }
        }
    }

    fn on_bool(&mut self, depth: usize, value: bool) {
        self.last_key = None;
        if depth == 1 {
            match self.take_top_key() {
                TopKey::Stream => self.stream = value,
                TopKey::Model => self.model = None,
                TopKey::Other => {}
            }
        }
    }

    fn on_null(&mut self, depth: usize) {
        self.last_key = None;
        if depth == 1 {
            match self.take_top_key() {
                TopKey::Model => self.model = None,
                TopKey::Stream => self.stream = false,
                TopKey::Other => {}
            }
        }
    }
}

/// Scan a complete JSON object body for top-level `model` / `stream`.
/// Invalid or non-object JSON yields the default (no model, no rewrite).
#[cfg(test)]
pub fn scan_request_json(bytes: &[u8]) -> RequestScan {
    let mut tok = JsonTokenizer::new(RequestScanSink::default());
    tok.feed(bytes);
    let valid = tok.finish();
    tok.into_sink().finish(valid)
}

struct SpoolFile {
    path: TempPath,
    len: usize,
}

enum ReceivedBody {
    Inline(Bytes),
    Spool(SpoolFile),
}

fn merge_generation_defaults(
    value: &mut serde_json::Value,
    defaults: &GenerationDefaults,
) -> Result<(), ApiError> {
    let object = value.as_object_mut().ok_or_else(|| {
        ApiError::new(
            400,
            "invalid_request_error",
            "request body must be a JSON object",
        )
    })?;
    if let Some(value) = defaults.temperature
        && !object.contains_key("temperature")
    {
        object.insert("temperature".into(), serde_json::json!(value));
    }
    if let Some(value) = defaults.top_p
        && !object.contains_key("top_p")
        && !object.contains_key("topP")
    {
        object.insert("top_p".into(), serde_json::json!(value));
    }
    if let Some(value) = defaults.top_k
        && !object.contains_key("top_k")
        && !object.contains_key("topK")
    {
        object.insert("top_k".into(), serde_json::json!(value));
    }
    Ok(())
}

pub struct ReceivedRequest {
    body: ReceivedBody,
    pub scan: RequestScan,
}

impl ReceivedRequest {
    #[cfg(test)]
    pub fn is_spooled(&self) -> bool {
        matches!(self.body, ReceivedBody::Spool(_))
    }

    #[cfg(test)]
    pub fn spool_path(&self) -> Option<&Path> {
        match &self.body {
            ReceivedBody::Spool(s) => Some(s.path.as_ref()),
            ReceivedBody::Inline(_) => None,
        }
    }

    /// Materializes the body as bytes (used for small control payloads).
    pub async fn into_bytes(self) -> Result<Vec<u8>, ApiError> {
        match self.body {
            ReceivedBody::Inline(bytes) => Ok(bytes.to_vec()),
            ReceivedBody::Spool(spool) => {
                let path: &Path = spool.path.as_ref();
                tokio::fs::read(path).await.map_err(spool_io_error)
            }
        }
    }

    /// Converts the received body into a reqwest body, optionally rewriting
    /// top-level `"model"` string values to `rewrite_to`.
    pub async fn into_forward_body(
        self,
        rewrite_to: Option<&str>,
    ) -> Result<(reqwest::Body, usize), ApiError> {
        match self.body {
            ReceivedBody::Inline(bytes) => {
                if let Some(to) = rewrite_to {
                    let mut rewriter = JsonModelRewriter::replace_all(to);
                    let mut out = Vec::with_capacity(bytes.len() + 16);
                    rewriter.feed(&bytes, &mut out);
                    rewriter.finish(&mut out);
                    let len = out.len();
                    Ok((reqwest::Body::from(Bytes::from(out)), len))
                } else {
                    let len = bytes.len();
                    Ok((reqwest::Body::from(bytes), len))
                }
            }
            ReceivedBody::Spool(spool) => {
                let (file, path, len, rewriter) = if let Some(to) = rewrite_to {
                    let quoted_len = serde_json::to_string(to).map(|s| s.len()).unwrap_or(0);
                    if let Some(len) = self.scan.rewritten_len(spool.len, quoted_len) {
                        let path: &Path = spool.path.as_ref();
                        let file = tokio::fs::File::open(path).await.map_err(|e| {
                            ApiError::new(
                                500,
                                "internal_error",
                                format!("could not reopen request body spool: {e}"),
                            )
                        })?;
                        (
                            file,
                            spool.path,
                            len,
                            Some(JsonModelRewriter::replace_all(to)),
                        )
                    } else {
                        let (file, path, len) = rewrite_spool(&spool.path, to).await?;
                        (file, path, len, None)
                    }
                } else {
                    let path: &Path = spool.path.as_ref();
                    let file = tokio::fs::File::open(path).await.map_err(|e| {
                        ApiError::new(
                            500,
                            "internal_error",
                            format!("could not reopen request body spool: {e}"),
                        )
                    })?;
                    (file, spool.path, spool.len, None)
                };
                let state = FileBodyState {
                    file,
                    _path: path,
                    rewriter,
                    done: false,
                };
                let stream = futures_util::stream::unfold(state, |mut state| async move {
                    if state.done {
                        return None;
                    }
                    loop {
                        let mut buf = vec![0u8; 64 * 1024];
                        match state.file.read(&mut buf).await {
                            Ok(0) => {
                                state.done = true;
                                let mut out = Vec::new();
                                if let Some(rw) = state.rewriter.as_mut() {
                                    rw.finish(&mut out);
                                }
                                if out.is_empty() {
                                    return None;
                                }
                                return Some((Ok(Bytes::from(out)), state));
                            }
                            Ok(n) => {
                                buf.truncate(n);
                                match state.rewriter.as_mut() {
                                    Some(rw) => {
                                        let mut out = Vec::new();
                                        rw.feed(&buf, &mut out);
                                        if out.is_empty() {
                                            continue;
                                        }
                                        return Some((Ok(Bytes::from(out)), state));
                                    }
                                    None => return Some((Ok(Bytes::from(buf)), state)),
                                }
                            }
                            Err(e) => {
                                state.done = true;
                                return Some((Err(e), state));
                            }
                        }
                    }
                });
                Ok((reqwest::Body::wrap_stream(stream), len))
            }
        }
    }

    /// Forwards a request with model generation defaults. Existing client
    /// values always win. Bodies that need defaults are materialized and
    /// merged as JSON; the ordinary streaming/spooling path is unchanged when
    /// no defaults are configured.
    pub async fn into_forward_body_with_defaults(
        self,
        rewrite_to: Option<&str>,
        defaults: &GenerationDefaults,
    ) -> Result<(reqwest::Body, usize), ApiError> {
        if defaults.temperature.is_none() && defaults.top_p.is_none() && defaults.top_k.is_none() {
            return self.into_forward_body(rewrite_to).await;
        }
        let bytes = self.into_bytes().await?;
        let mut value: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| {
            ApiError::new(
                400,
                "invalid_request_error",
                "request body must be valid JSON",
            )
        })?;
        merge_generation_defaults(&mut value, defaults)?;
        let mut out = serde_json::to_vec(&value).map_err(|err| {
            ApiError::new(
                500,
                "internal_error",
                format!("could not encode request: {err}"),
            )
        })?;
        if let Some(to) = rewrite_to {
            let mut rewriter = JsonModelRewriter::replace_all(to);
            let mut rewritten = Vec::with_capacity(out.len() + 16);
            rewriter.feed(&out, &mut rewritten);
            rewriter.finish(&mut rewritten);
            out = rewritten;
        }
        let len = out.len();
        Ok((reqwest::Body::from(Bytes::from(out)), len))
    }
}

struct FileBodyState {
    file: tokio::fs::File,
    _path: TempPath,
    rewriter: Option<JsonModelRewriter>,
    done: bool,
}

/// Reads the full request body with a hard size limit, keeping small bodies in
/// memory and spooling larger ones to a 0600 temporary file. Body reads abort
/// promptly with `503 shutting_down` once the forced shutdown phase is reached.
pub async fn read_request_body(
    body: Body,
    limit: usize,
    scan_json: bool,
    mut shutdown: watch::Receiver<ShutdownPhase>,
) -> Result<ReceivedRequest, ApiError> {
    let mut stream = body.into_data_stream();
    let mut inline: Vec<u8> = Vec::new();
    let mut writer: Option<tokio::fs::File> = None;
    let mut temp: Option<TempPath> = None;
    let mut total: usize = 0;
    let mut tokenizer = if scan_json {
        Some(JsonTokenizer::new(RequestScanSink::default()))
    } else {
        None
    };

    loop {
        let next = tokio::select! {
            next = stream.next() => next,
            _ = wait_for_forced(&mut shutdown) => return Err(shutting_down_error()),
        };
        let Some(item) = next else { break };
        let chunk = match item {
            Ok(chunk) => chunk,
            Err(err) => {
                if shutdown.borrow().is_forced() {
                    return Err(shutting_down_error());
                }
                return Err(ApiError::new(
                    400,
                    "invalid_request_error",
                    format!("could not read request body: {err}"),
                ));
            }
        };
        if chunk.is_empty() {
            continue;
        }
        total = match total.checked_add(chunk.len()) {
            Some(total) if total <= limit => total,
            _ => return Err(ApiError::body_too_large(limit)),
        };
        if let Some(tok) = tokenizer.as_mut() {
            tok.feed(&chunk);
        }
        if let Some(w) = writer.as_mut() {
            w.write_all(&chunk).await.map_err(spool_io_error)?;
        } else if inline.len() + chunk.len() <= INLINE_BODY_LIMIT {
            inline.extend_from_slice(&chunk);
        } else {
            let (mut file, path) = tokio::task::spawn_blocking(create_spool)
                .await
                .map_err(|err| spool_io_error(std::io::Error::other(err)))?
                .map_err(spool_io_error)?;
            if !inline.is_empty() {
                file.write_all(&inline).await.map_err(spool_io_error)?;
                inline.clear();
            }
            file.write_all(&chunk).await.map_err(spool_io_error)?;
            writer = Some(file);
            temp = Some(path);
        }
    }

    let scan = if let Some(mut tok) = tokenizer {
        let valid = tok.finish();
        tok.into_sink().finish(valid)
    } else {
        RequestScan::default()
    };

    if let Some(mut w) = writer {
        w.flush().await.map_err(spool_io_error)?;
        drop(w);
    }

    let body = if let Some(path) = temp {
        ReceivedBody::Spool(SpoolFile { path, len: total })
    } else {
        ReceivedBody::Inline(Bytes::from(inline))
    };
    Ok(ReceivedRequest { body, scan })
}

fn spool_io_error(err: std::io::Error) -> ApiError {
    ApiError::new(
        500,
        "internal_error",
        format!("could not write request body spool: {err}"),
    )
}

fn create_spool() -> std::io::Result<(tokio::fs::File, TempPath)> {
    let prefix = format!("{SPOOL_PREFIX}{}-", std::process::id());
    let named = tempfile::Builder::new()
        .prefix(&prefix)
        .suffix(".tmp")
        .tempfile_in(std::env::temp_dir())?;
    let (std_file, path) = named.into_parts();
    Ok((tokio::fs::File::from_std(std_file), path))
}

/// Rewrites a spooled body into a new private temporary file and returns the
/// file together with its actual byte length. This keeps the forwarded body
/// and its Content-Length consistent even when the request scan is invalid or
/// disabled.
async fn rewrite_spool(
    path: &Path,
    to: &str,
) -> Result<(tokio::fs::File, TempPath, usize), ApiError> {
    let mut input = tokio::fs::File::open(path).await.map_err(|e| {
        ApiError::new(
            500,
            "internal_error",
            format!("could not reopen request body spool: {e}"),
        )
    })?;
    let (mut output, output_path) = tokio::task::spawn_blocking(create_spool)
        .await
        .map_err(|err| spool_io_error(std::io::Error::other(err)))?
        .map_err(spool_io_error)?;
    let mut rewriter = JsonModelRewriter::replace_all(to);
    let mut len = 0usize;

    loop {
        let mut buf = vec![0u8; 64 * 1024];
        let n = input.read(&mut buf).await.map_err(spool_io_error)?;
        if n == 0 {
            break;
        }
        buf.truncate(n);
        let mut out = Vec::new();
        rewriter.feed(&buf, &mut out);
        if !out.is_empty() {
            output.write_all(&out).await.map_err(spool_io_error)?;
            len = len.checked_add(out.len()).ok_or_else(|| {
                ApiError::new(500, "internal_error", "rewritten request body is too large")
            })?;
        }
    }

    let mut out = Vec::new();
    rewriter.finish(&mut out);
    if !out.is_empty() {
        output.write_all(&out).await.map_err(spool_io_error)?;
        len = len.checked_add(out.len()).ok_or_else(|| {
            ApiError::new(500, "internal_error", "rewritten request body is too large")
        })?;
    }
    output.flush().await.map_err(spool_io_error)?;
    output
        .seek(std::io::SeekFrom::Start(0))
        .await
        .map_err(spool_io_error)?;
    Ok((output, output_path, len))
}

#[cfg(test)]
pub fn spool_file_prefixes_for_pid(pid: u32) -> String {
    format!("{SPOOL_PREFIX}{pid}-")
}

/// Removes stale spool files left behind by crashed processes. Files whose
/// owning PID is still alive and younger than 24 hours are left untouched.
pub fn cleanup_stale_spools() {
    let dir = std::env::temp_dir();
    let Ok(entries) = fs::read_dir(&dir) else {
        return;
    };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        let Some(rest) = name.strip_prefix(SPOOL_PREFIX) else {
            continue;
        };
        let Some((pid_part, _)) = rest.split_once('-') else {
            continue;
        };
        let Ok(pid) = pid_part.parse::<i32>() else {
            continue;
        };
        let path = entry.path();
        let old = entry
            .metadata()
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| now.duration_since(t).ok())
            .is_some_and(|age| age > Duration::from_secs(24 * 60 * 60));
        if pid <= 0 || !process_is_alive(pid) || old {
            let _ = fs::remove_file(path);
        }
    }
}

fn process_is_alive(pid: i32) -> bool {
    if pid <= 0 {
        return false;
    }
    unsafe {
        if libc::kill(pid, 0) == 0 {
            return true;
        }
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json_stream::JsonTokenizer;
    use futures_util::stream;
    use std::os::unix::fs::PermissionsExt;

    fn scan_chunked(input: &[u8], chunk_size: usize) -> RequestScan {
        let mut tok = JsonTokenizer::new(RequestScanSink::default());
        for chunk in input.chunks(chunk_size.max(1)) {
            tok.feed(chunk);
        }
        let valid = tok.finish();
        tok.into_sink().finish(valid)
    }

    #[test]
    fn request_scanner_extracts_model_and_stream_across_chunk_boundaries() {
        let cases: &[(&str, Option<&str>, bool)] = &[
            (r#"{"stream":true,"model":"a"}"#, Some("a"), true),
            (
                r#"{"model":"A\u0020Alias","stream":true}"#,
                Some("A Alias"),
                true,
            ),
            (
                r#"{"mod\u0065l":"a","nested":{"model":"n","stream":true},"stream":false}"#,
                Some("a"),
                false,
            ),
            (
                r#"{"metadata":{"model":"nested"},"messages":[]}"#,
                None,
                false,
            ),
            (r#"{"model":"a",}"#, None, false),
            (r#"[{"model":"a","stream":true}]"#, None, false),
            (r#"{"model":"","stream":true}"#, None, false),
            (r#"{"model":"   ","stream":true}"#, None, false),
            (r#"{"model":123,"stream":true}"#, None, false),
            (r#"{"model":"a","stream":"yes"}"#, Some("a"), false),
        ];
        for (input, model, stream) in cases {
            for chunk_size in [1usize, 2, 3, 5, 17, usize::MAX] {
                let scan = scan_chunked(input.as_bytes(), chunk_size);
                assert_eq!(
                    scan.model.as_deref(),
                    *model,
                    "input={input} chunk={chunk_size}"
                );
                assert_eq!(scan.stream, *stream, "input={input} chunk={chunk_size}");
            }
            // Every split point for the shorter inputs.
            if input.len() <= 160 {
                for split in 0..=input.len() {
                    if !input.is_char_boundary(split) {
                        continue;
                    }
                    let mut tok = JsonTokenizer::new(RequestScanSink::default());
                    tok.feed(&input.as_bytes()[..split]);
                    tok.feed(&input.as_bytes()[split..]);
                    let valid = tok.finish();
                    let scan = tok.into_sink().finish(valid);
                    assert_eq!(scan.model.as_deref(), *model, "split={split} input={input}");
                    assert_eq!(scan.stream, *stream, "split={split} input={input}");
                }
            }
        }
    }

    #[test]
    fn request_scanner_handles_large_irrelevant_values() {
        let pad = "x".repeat(300_000);
        let input = format!(
            r#"{{"pad":"{pad}","arr":[1,2,{{"model":"nested"}}],"model":"owner/Model","stream":true}}"#
        );
        let scan = scan_chunked(input.as_bytes(), 4096);
        assert_eq!(scan.model.as_deref(), Some("owner/Model"));
        assert!(scan.stream);
        assert_eq!(scan.model_string_count, 1);
        let replaced = JsonModelRewriter::replace_all("upstream");
        let mut out = Vec::new();
        let mut replaced = replaced;
        replaced.feed(input.as_bytes(), &mut out);
        replaced.finish(&mut out);
        let quoted = serde_json::to_string("upstream").unwrap().len();
        assert_eq!(scan.rewritten_len(input.len(), quoted), Some(out.len()));
    }

    #[test]
    fn prompt_token_estimate_counts_chat_and_legacy_shapes() {
        // Chat: 8 + 16 = 24 characters -> 6 tokens; role/model do not count.
        let scan = scan_request_json(
            br#"{"model":"m","messages":[{"role":"system","content":"12345678"},{"role":"user","content":"1234567890123456"}]}"#,
        );
        assert_eq!(scan.estimated_prompt_tokens, Some(6));
        // Content parts: text counts; image_url (not in the allowlist) does not.
        let scan = scan_request_json(
            br#"{"messages":[{"role":"user","content":[{"type":"text","text":"12345678"},{"type":"image_url","image_url":{"url":"12345678901234567890"}}]}]}"#,
        );
        assert_eq!(scan.estimated_prompt_tokens, Some(2));
        // Legacy completions: prompt as a string and as an array.
        assert_eq!(
            scan_request_json(br#"{"prompt":"12345678"}"#).estimated_prompt_tokens,
            Some(2)
        );
        assert_eq!(
            scan_request_json(br#"{"prompt":["12345678","12345678"]}"#).estimated_prompt_tokens,
            Some(4)
        );
        // Responses: instructions + input string.
        assert_eq!(
            scan_request_json(br#"{"instructions":"12345678","input":"12345678"}"#)
                .estimated_prompt_tokens,
            Some(4)
        );
        // No prompt field / empty prompt -> None.
        assert_eq!(
            scan_request_json(br#"{"model":"m","stream":true}"#).estimated_prompt_tokens,
            None
        );
        assert_eq!(
            scan_request_json(br#"{"prompt":""}"#).estimated_prompt_tokens,
            None
        );
        // Invalid JSON is handled like the rest of the scan.
        assert_eq!(
            scan_request_json(br#"{"prompt":"12345678""#).estimated_prompt_tokens,
            None
        );
    }

    #[test]
    fn prompt_token_estimate_uses_raw_length_for_overlong_strings() {
        let pad = "x".repeat(4096 + 100);
        let input = format!(r#"{{"prompt":"{pad}"}}"#);
        let scan = scan_chunked(input.as_bytes(), 1024);
        assert!(scan.estimated_prompt_tokens.is_some_and(|t| t > 1000));
    }

    #[test]
    fn scan_request_json_helper_falls_back_for_invalid_json() {
        let scan = scan_request_json(br#"{"model":"a","stream":true}"#);
        assert_eq!(scan.model.as_deref(), Some("a"));
        assert!(scan.stream);
        let scan = scan_request_json(br#"{"model":"a""#);
        assert!(scan.model.is_none());
        assert!(!scan.stream);
        assert_eq!(scan.rewritten_len(10, 4), None);
    }

    #[tokio::test]
    async fn read_request_body_keeps_small_bodies_inline() {
        let (_tx, rx) = watch::channel(ShutdownPhase::Running);
        let input = br#"{"model":"a","stream":true,"messages":[]}"#;
        let body = Body::from(Bytes::from_static(input));
        let req = read_request_body(body, 1024 * 1024, true, rx)
            .await
            .unwrap();
        assert!(!req.is_spooled());
        assert_eq!(req.scan.model.as_deref(), Some("a"));
        assert!(req.scan.stream);
        assert_eq!(req.into_bytes().await.unwrap(), input);
    }

    #[tokio::test]
    async fn read_request_body_spools_large_body_and_cleans_up() {
        let (_tx, rx) = watch::channel(ShutdownPhase::Running);
        let pad = "x".repeat(INLINE_BODY_LIMIT + 100_000);
        let input = format!(r#"{{"pad":"{pad}","model":"A Alias","stream":false}}"#);
        let chunks: Vec<Result<Bytes, std::io::Error>> = input
            .as_bytes()
            .chunks(32 * 1024)
            .map(|chunk| Ok(Bytes::copy_from_slice(chunk)))
            .collect();
        let body = Body::from_stream(stream::iter(chunks));
        let req = read_request_body(body, 4 * 1024 * 1024, true, rx)
            .await
            .unwrap();
        assert!(req.is_spooled());
        assert_eq!(req.scan.model.as_deref(), Some("A Alias"));
        let path = req.spool_path().unwrap().to_path_buf();
        assert!(path.exists());
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert_eq!(
            std::fs::metadata(&path).unwrap().len() as usize,
            input.len()
        );
        drop(req);
        assert!(!path.exists(), "spool file should be removed on drop");
    }

    #[tokio::test]
    async fn read_request_body_rejects_over_limit_and_cleans_spool() {
        let (_tx, rx) = watch::channel(ShutdownPhase::Running);
        let pad = "x".repeat(INLINE_BODY_LIMIT + 50_000);
        let input = format!(r#"{{"model":"a","pad":"{pad}"}}"#);
        let chunks: Vec<Result<Bytes, std::io::Error>> = input
            .as_bytes()
            .chunks(16 * 1024)
            .map(|chunk| Ok(Bytes::copy_from_slice(chunk)))
            .collect();
        let limit = INLINE_BODY_LIMIT + 1000;
        let body = Body::from_stream(stream::iter(chunks));
        let err = match read_request_body(body, limit, true, rx).await {
            Ok(_) => panic!("expected 413"),
            Err(err) => err,
        };
        assert_eq!(err.status, 413);
        assert_eq!(err.code.as_deref(), Some("request_too_large"));
    }

    #[tokio::test]
    async fn read_request_body_reports_stream_errors_as_read_failures() {
        let (_tx, rx) = watch::channel(ShutdownPhase::Running);
        let chunks: Vec<Result<Bytes, std::io::Error>> =
            vec![Err(std::io::Error::other("client disconnected"))];
        let body = Body::from_stream(stream::iter(chunks));
        let err = match read_request_body(body, 1024 * 1024, true, rx).await {
            Ok(_) => panic!("expected a body read error"),
            Err(err) => err,
        };
        assert_eq!(err.status, 400);
        assert_eq!(err.code.as_deref(), Some("invalid_request_error"));
    }

    #[tokio::test]
    async fn read_request_body_aborts_on_forced_shutdown() {
        let (tx, rx) = watch::channel(ShutdownPhase::Running);
        let pending = stream::once(async {
            tokio::time::sleep(Duration::from_secs(5)).await;
            Ok::<Bytes, std::io::Error>(Bytes::from_static(b"{}"))
        });
        let body = Body::from_stream(pending);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            tx.send_replace(ShutdownPhase::Forced);
        });
        let started = std::time::Instant::now();
        let err = tokio::time::timeout(
            Duration::from_secs(1),
            read_request_body(body, 1024 * 1024, true, rx),
        )
        .await
        .unwrap()
        .err()
        .expect("should abort");
        assert_eq!(err.status, 503);
        assert_eq!(err.code.as_deref(), Some("shutting_down"));
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn cleanup_stale_spools_removes_dead_pid_files_only() {
        let dir = std::env::temp_dir();
        let dead_prefix = spool_file_prefixes_for_pid(999_999);
        let alive_prefix = spool_file_prefixes_for_pid(std::process::id());
        let dead = dir.join(format!("{dead_prefix}stale.tmp"));
        let alive = dir.join(format!("{alive_prefix}active.tmp"));
        std::fs::write(&dead, b"stale").unwrap();
        std::fs::write(&alive, b"active").unwrap();
        cleanup_stale_spools();
        assert!(!dead.exists());
        assert!(alive.exists());
        let _ = std::fs::remove_file(alive);
    }

    #[test]
    fn generation_defaults_fill_only_missing_client_values() {
        let defaults = GenerationDefaults {
            temperature: Some(0.7),
            top_p: Some(0.9),
            top_k: Some(40),
        };
        let mut value = serde_json::json!({
            "model": "display-name",
            "temperature": 0.2,
            "topP": 0.8
        });
        merge_generation_defaults(&mut value, &defaults).unwrap();
        assert_eq!(value["temperature"], 0.2);
        assert_eq!(value["topP"], 0.8);
        assert!(value.get("top_p").is_none());
        assert_eq!(value["top_k"], 40);

        let mut legacy_alias = serde_json::json!({"top_p": 0.4, "topK": 20});
        merge_generation_defaults(&mut legacy_alias, &defaults).unwrap();
        assert_eq!(legacy_alias["top_p"], 0.4);
        assert_eq!(legacy_alias["topK"], 20);
        assert_eq!(legacy_alias["temperature"], 0.7);
    }
}
