use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use flate2::write::GzEncoder;
use flate2::Compression;
use reqwest::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::error::AppError;
use crate::es::client::{encode_path_segment, EsClient};

const SAMPLE_LIMIT: usize = 50;
const MAX_SEARCH_BODY_BYTES: usize = 2 * 1024 * 1024;
const MAX_LIMIT: u32 = 10_000;
const MAX_RETRIES: u32 = 20;
const MAX_RETRY_DELAY_MS: u64 = 300_000;
const MIN_TIMEOUT_MS: u64 = 1_000;
const MAX_TIMEOUT_MS: u64 = 7 * 24 * 60 * 60 * 1000;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportRequest {
    pub index_pattern: String,
    pub output_path: String,
    pub limit: u32,
    pub scroll_time: String,
    pub retry_attempts: u32,
    pub retry_delay_ms: u64,
    pub timeout_ms: u64,
    pub search_body: String,
    pub source_only: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportMatch {
    pub open_count: usize,
    pub closed_count: usize,
    pub open_docs: u64,
    pub sample: Vec<String>,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportProgress {
    pub phase: String,
    pub open_indices: usize,
    pub closed_indices: usize,
    pub docs_written: u64,
    pub uncompressed_bytes: u64,
    pub batches: u64,
    pub total: Option<u64>,
    pub total_relation: Option<String>,
    pub last_index: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportResult {
    pub output_path: String,
    pub cancelled: bool,
    pub open_indices: usize,
    pub closed_indices: usize,
    pub docs_written: u64,
    pub uncompressed_bytes: u64,
    pub output_bytes: u64,
    pub batches: u64,
    pub elapsed_ms: u64,
    pub total: Option<u64>,
    pub total_relation: Option<String>,
}

struct PreparedExport {
    pattern: String,
    output_path: PathBuf,
    limit: u32,
    scroll: String,
    retry_attempts: u32,
    retry_delay: Duration,
    timeout: Duration,
    search_body: String,
    source_only: bool,
}

struct ScrollPage {
    scroll_id: Option<String>,
    hits: Vec<Value>,
    total: Option<u64>,
    total_relation: Option<String>,
}

struct PageWrite {
    docs: u64,
    uncompressed_bytes: u64,
    last_index: Option<String>,
}

struct PartialFile {
    path: PathBuf,
    keep: bool,
}

impl Drop for PartialFile {
    fn drop(&mut self) {
        if !self.keep {
            let _ = fs::remove_file(&self.path);
        }
    }
}

impl EsClient {
    pub async fn preview_export(&self, index_pattern: &str) -> Result<ExportMatch, AppError> {
        let pattern = validate_index_pattern(index_pattern)?;
        self.match_pattern(&pattern).await
    }

    pub async fn export_data(
        &self,
        request: ExportRequest,
        cancel: &AtomicBool,
        mut on_progress: impl FnMut(&ExportProgress),
    ) -> Result<ExportResult, AppError> {
        let prepared = prepare_export(request)?;
        let matched = self.match_pattern(&prepared.pattern).await?;
        if matched.open_count == 0 {
            if matched.closed_count > 0 {
                return Err(AppError::msg(format!(
                    "匹配到 {} 个已关闭索引，没有可导出的开放索引",
                    matched.closed_count
                )));
            }
            return Err(AppError::msg("没有匹配的索引"));
        }

        let mut progress = ExportProgress {
            phase: "matched".into(),
            open_indices: matched.open_count,
            closed_indices: matched.closed_count,
            docs_written: 0,
            uncompressed_bytes: 0,
            batches: 0,
            total: None,
            total_relation: None,
            last_index: None,
        };
        on_progress(&progress);

        let http = self.with_timeout(prepared.timeout)?;
        let started = Instant::now();
        let mut scroll_id = None;
        let write_result = write_scroll(
            &http,
            &prepared,
            &matched,
            cancel,
            &mut progress,
            &mut on_progress,
            &mut scroll_id,
        )
        .await;
        clear_scroll_best_effort(&http, scroll_id.as_deref()).await;

        match write_result {
            Ok(mut result) => {
                result.elapsed_ms = started.elapsed().as_millis() as u64;
                Ok(result)
            }
            Err(err) if err.is_cancelled() => Ok(ExportResult {
                output_path: String::new(),
                cancelled: true,
                open_indices: matched.open_count,
                closed_indices: matched.closed_count,
                docs_written: progress.docs_written,
                uncompressed_bytes: progress.uncompressed_bytes,
                output_bytes: 0,
                batches: progress.batches,
                elapsed_ms: started.elapsed().as_millis() as u64,
                total: progress.total,
                total_relation: progress.total_relation.clone(),
            }),
            Err(err) => Err(err),
        }
    }

    async fn match_pattern(&self, pattern: &str) -> Result<ExportMatch, AppError> {
        let indices = self.cat_indices(Some(pattern)).await?;
        let mut sample = Vec::new();
        let mut open_count = 0usize;
        let mut closed_count = 0usize;
        let mut open_docs = 0u64;

        for index in indices {
            if index.status.eq_ignore_ascii_case("open") {
                open_count += 1;
                open_docs = open_docs.saturating_add(index.docs_count);
                if sample.len() < SAMPLE_LIMIT {
                    sample.push(index.name);
                }
            } else {
                closed_count += 1;
            }
        }

        Ok(ExportMatch {
            truncated: open_count > sample.len(),
            open_count,
            closed_count,
            open_docs,
            sample,
        })
    }
}

async fn write_scroll(
    client: &EsClient,
    prepared: &PreparedExport,
    matched: &ExportMatch,
    cancel: &AtomicBool,
    progress: &mut ExportProgress,
    on_progress: &mut impl FnMut(&ExportProgress),
    scroll_id: &mut Option<String>,
) -> Result<ExportResult, AppError> {
    let temp_path = partial_path(&prepared.output_path);
    let mut partial = PartialFile {
        path: temp_path,
        keep: false,
    };
    let file = File::create(&partial.path).map_err(|err| {
        AppError::msg(format!(
            "无法创建临时文件 {}：{err}",
            partial.path.display()
        ))
    })?;
    let mut encoder = GzEncoder::new(file, Compression::default());

    let search_path = format!(
        "/{}/_search?scroll={}&ignore_unavailable=true&expand_wildcards=open,hidden&allow_no_indices=false",
        encode_path_segment(&prepared.pattern),
        encode_path_segment(&prepared.scroll),
    );
    let first_body = send_with_retry(
        client,
        Method::POST,
        &search_path,
        Some(prepared.search_body.clone()),
        prepared,
        cancel,
    )
    .await?;
    let mut page = parse_scroll_page(&first_body)?;
    *scroll_id = page.scroll_id.clone();

    loop {
        if cancel.load(Ordering::Acquire) {
            return Err(AppError::Cancelled);
        }
        if page.hits.is_empty() {
            break;
        }

        let written = write_hits(&mut encoder, &page.hits, prepared.source_only)?;
        progress.phase = "writing".into();
        progress.docs_written = progress.docs_written.saturating_add(written.docs);
        progress.uncompressed_bytes = progress
            .uncompressed_bytes
            .saturating_add(written.uncompressed_bytes);
        progress.batches = progress.batches.saturating_add(1);
        progress.total = page.total.or(progress.total);
        progress.total_relation = page
            .total_relation
            .clone()
            .or(progress.total_relation.clone());
        progress.last_index = written.last_index.or(progress.last_index.clone());
        on_progress(progress);

        let Some(current_id) = page.scroll_id.clone() else {
            if page.hits.len() as u32 >= prepared.limit {
                return Err(AppError::msg("导出响应缺少 scroll_id，已停止以免漏数"));
            }
            break;
        };
        *scroll_id = Some(current_id.clone());
        let next_body = json!({
            "scroll": prepared.scroll,
            "scroll_id": current_id,
        })
        .to_string();
        let body = send_with_retry(
            client,
            Method::POST,
            "/_search/scroll",
            Some(next_body),
            prepared,
            cancel,
        )
        .await?;
        page = parse_scroll_page(&body)?;
        if page.scroll_id.is_some() {
            *scroll_id = page.scroll_id.clone();
        }
    }

    let file = encoder
        .finish()
        .map_err(|err| AppError::msg(format!("完成 gzip 压缩失败：{err}")))?;
    file.sync_all()
        .map_err(|err| AppError::msg(format!("写入磁盘失败：{err}")))?;
    drop(file);

    if let Err(err) = replace_file(&partial.path, &prepared.output_path) {
        partial.keep = true;
        return Err(AppError::msg(format!(
            "数据已写入临时文件 {}，但无法保存到目标路径：{err}",
            partial.path.display()
        )));
    }
    partial.keep = true;

    let output_bytes = fs::metadata(&prepared.output_path)
        .map(|meta| meta.len())
        .unwrap_or(0);

    Ok(ExportResult {
        output_path: prepared.output_path.display().to_string(),
        cancelled: false,
        open_indices: matched.open_count,
        closed_indices: matched.closed_count,
        docs_written: progress.docs_written,
        uncompressed_bytes: progress.uncompressed_bytes,
        output_bytes,
        batches: progress.batches,
        elapsed_ms: 0,
        total: progress.total,
        total_relation: progress.total_relation.clone(),
    })
}

fn write_hits<W: Write>(
    writer: &mut W,
    hits: &[Value],
    source_only: bool,
) -> Result<PageWrite, AppError> {
    let mut docs = 0u64;
    let mut uncompressed_bytes = 0u64;
    let mut last_index = None;

    let empty = Value::Object(Default::default());
    for hit in hits {
        if !hit.is_object() {
            return Err(AppError::msg("导出响应中的文档格式无效"));
        }
        let payload = if source_only {
            hit.get("_source").unwrap_or(&empty)
        } else {
            hit
        };
        let line = serde_json::to_vec(payload)
            .map_err(|err| AppError::msg(format!("序列化文档失败：{err}")))?;
        writer
            .write_all(&line)
            .map_err(|err| AppError::msg(format!("写入导出文件失败：{err}")))?;
        writer
            .write_all(b"\n")
            .map_err(|err| AppError::msg(format!("写入导出文件失败：{err}")))?;
        docs = docs.saturating_add(1);
        uncompressed_bytes = uncompressed_bytes.saturating_add((line.len() + 1) as u64);
        if let Some(name) = hit.get("_index").and_then(|value| value.as_str()) {
            last_index = Some(name.to_string());
        }
    }

    Ok(PageWrite {
        docs,
        uncompressed_bytes,
        last_index,
    })
}

async fn send_with_retry(
    client: &EsClient,
    method: Method,
    path: &str,
    body: Option<String>,
    prepared: &PreparedExport,
    cancel: &AtomicBool,
) -> Result<String, AppError> {
    let mut attempt = 0u32;
    loop {
        if cancel.load(Ordering::Acquire) {
            return Err(AppError::Cancelled);
        }
        let pending = client.send_raw(method.clone(), path, body.clone());
        match cancellable(cancel, pending).await {
            Ok(Ok((status, text))) if status.is_success() => return Ok(text),
            Ok(Ok((status, text)))
                if retryable_status(status) && attempt < prepared.retry_attempts =>
            {
                attempt += 1;
                sleep_cancellable(prepared.retry_delay, cancel).await?;
                let _ = text;
            }
            Ok(Ok((status, text))) => return Err(AppError::from_status(status.as_u16(), &text)),
            Ok(Err(err)) if err.is_cancelled() => return Err(err),
            Ok(Err(err)) if err.is_retryable_network() && attempt < prepared.retry_attempts => {
                attempt += 1;
                sleep_cancellable(prepared.retry_delay, cancel).await?;
            }
            Ok(Err(err)) => return Err(err),
            Err(err) => return Err(err),
        }
    }
}

async fn cancellable<T>(
    cancel: &AtomicBool,
    future: impl std::future::Future<Output = T>,
) -> Result<T, AppError> {
    let mut future = std::pin::pin!(future);
    loop {
        if cancel.load(Ordering::Acquire) {
            return Err(AppError::Cancelled);
        }
        tokio::select! {
            biased;
            result = &mut future => return Ok(result),
            _ = tokio::time::sleep(Duration::from_millis(200)) => {}
        }
    }
}

async fn sleep_cancellable(delay: Duration, cancel: &AtomicBool) -> Result<(), AppError> {
    let step = Duration::from_millis(200);
    let mut left = delay;
    while !left.is_zero() {
        if cancel.load(Ordering::Acquire) {
            return Err(AppError::Cancelled);
        }
        let slice = step.min(left);
        tokio::time::sleep(slice).await;
        left = left.saturating_sub(slice);
    }
    Ok(())
}

async fn clear_scroll_best_effort(client: &EsClient, scroll_id: Option<&str>) {
    let Some(scroll_id) = scroll_id else {
        return;
    };
    let body = json!({ "scroll_id": scroll_id }).to_string();
    let clear = client.send_raw(Method::DELETE, "/_search/scroll", Some(body));
    let _ = tokio::time::timeout(Duration::from_secs(5), clear).await;
}

fn prepare_export(request: ExportRequest) -> Result<PreparedExport, AppError> {
    let pattern = validate_index_pattern(&request.index_pattern)?;
    let output_path = validate_output_path(&request.output_path)?;
    if request.limit == 0 || request.limit > MAX_LIMIT {
        return Err(AppError::msg(format!("批量大小需在 1 到 {MAX_LIMIT} 之间")));
    }
    if request.retry_attempts > MAX_RETRIES {
        return Err(AppError::msg(format!("重试次数不能超过 {MAX_RETRIES}")));
    }
    if request.retry_delay_ms > MAX_RETRY_DELAY_MS {
        return Err(AppError::msg(format!(
            "重试间隔不能超过 {MAX_RETRY_DELAY_MS} 毫秒"
        )));
    }
    if !(MIN_TIMEOUT_MS..=MAX_TIMEOUT_MS).contains(&request.timeout_ms) {
        return Err(AppError::msg(format!(
            "超时需在 {MIN_TIMEOUT_MS} 到 {MAX_TIMEOUT_MS} 毫秒之间"
        )));
    }

    Ok(PreparedExport {
        pattern,
        output_path,
        limit: request.limit,
        scroll: validate_scroll_time(&request.scroll_time)?,
        retry_attempts: request.retry_attempts,
        retry_delay: Duration::from_millis(request.retry_delay_ms),
        timeout: Duration::from_millis(request.timeout_ms),
        search_body: prepare_search_body(&request.search_body, request.limit)?,
        source_only: request.source_only,
    })
}

pub fn validate_index_pattern(pattern: &str) -> Result<String, AppError> {
    let pattern = pattern.trim();
    if pattern.is_empty() || pattern.len() > 1024 {
        return Err(AppError::msg("请填写索引匹配模式，长度不超过 1024"));
    }
    if pattern.split(',').any(|part| {
        let part = part.trim();
        part.is_empty() || part == "*" || part == "_all"
    }) {
        return Err(AppError::msg(
            "索引模式不能包含 *、_all 或空片段，请收窄到具体索引",
        ));
    }
    if pattern.contains("..") {
        return Err(AppError::msg(format!("非法的索引模式：{pattern}")));
    }
    let forbidden = [
        '/', '\\', ' ', '<', '>', '|', '"', ':', '#', '\n', '\r', '\t',
    ];
    if pattern
        .chars()
        .any(|ch| ch.is_control() || forbidden.contains(&ch))
    {
        return Err(AppError::msg(format!("非法的索引模式：{pattern}")));
    }
    Ok(pattern.to_string())
}

pub fn validate_scroll_time(value: &str) -> Result<String, AppError> {
    let value = value.trim();
    let (number, unit, max) = if let Some(number) = value.strip_suffix("ms") {
        (number, "ms", 86_400_000u64)
    } else if let Some(number) = value.strip_suffix('s') {
        (number, "s", 86_400)
    } else if let Some(number) = value.strip_suffix('m') {
        (number, "m", 1_440)
    } else if let Some(number) = value.strip_suffix('h') {
        (number, "h", 24)
    } else if let Some(number) = value.strip_suffix('d') {
        (number, "d", 1)
    } else {
        return Err(AppError::msg("scroll 时间格式无效，示例：30s、10m、1h"));
    };

    if number.is_empty() || !number.chars().all(|ch| ch.is_ascii_digit()) {
        return Err(AppError::msg("scroll 时间格式无效，示例：30s、10m、1h"));
    }
    let parsed = number
        .parse::<u64>()
        .map_err(|_| AppError::msg("scroll 时间格式无效，示例：30s、10m、1h"))?;
    if parsed == 0 || parsed > max {
        return Err(AppError::msg("scroll 时间需大于 0，且不超过 24 小时"));
    }
    Ok(format!("{parsed}{unit}"))
}

pub fn prepare_search_body(raw: &str, limit: u32) -> Result<String, AppError> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(AppError::msg("查询 JSON 不能为空"));
    }
    if raw.len() > MAX_SEARCH_BODY_BYTES {
        return Err(AppError::msg("查询 JSON 过大"));
    }
    let mut value: Value = serde_json::from_str(raw)
        .map_err(|err| AppError::msg(format!("查询 JSON 无法解析：{err}")))?;
    let Some(object) = value.as_object_mut() else {
        return Err(AppError::msg("查询 JSON 必须是对象"));
    };
    object.insert("size".into(), json!(limit));
    if !object.contains_key("sort") {
        object.insert("sort".into(), json!(["_doc"]));
    }
    serde_json::to_string(&value)
        .map_err(|err| AppError::msg(format!("查询 JSON 序列化失败：{err}")))
}

fn validate_output_path(path: &str) -> Result<PathBuf, AppError> {
    let path = PathBuf::from(path.trim());
    if !path.is_absolute() {
        return Err(AppError::msg("请选择绝对路径的输出文件"));
    }
    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("");
    if name.len() <= 3 || !name.to_ascii_lowercase().ends_with(".gz") {
        return Err(AppError::msg(
            "输出文件名需以 .gz 结尾，例如 logs_export.json.gz",
        ));
    }
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .ok_or_else(|| AppError::msg("输出目录无效"))?;
    if !parent.is_dir() {
        return Err(AppError::msg("输出目录不存在"));
    }
    if path.is_dir() {
        return Err(AppError::msg("输出路径是目录，请指定文件"));
    }
    Ok(path)
}

fn partial_path(output: &Path) -> PathBuf {
    let mut name = output
        .file_name()
        .map(|value| value.to_os_string())
        .unwrap_or_default();
    name.push(".partial");
    output.with_file_name(name)
}

fn replace_file(temp: &Path, output: &Path) -> io::Result<()> {
    if output.exists() {
        fs::remove_file(output)?;
    }
    fs::rename(temp, output)
}

fn parse_scroll_page(body: &str) -> Result<ScrollPage, AppError> {
    let value: Value = serde_json::from_str(body).map_err(|_| AppError::msg("无法解析导出响应"))?;
    let scroll_id = value
        .get("_scroll_id")
        .and_then(|item| item.as_str())
        .map(str::to_string);
    let hits = value
        .pointer("/hits/hits")
        .and_then(|item| item.as_array())
        .cloned()
        .unwrap_or_default();
    let (total, total_relation) = match value.pointer("/hits/total") {
        Some(Value::Number(number)) => (number.as_u64(), Some("eq".to_string())),
        Some(Value::Object(object)) => (
            object.get("value").and_then(|item| item.as_u64()),
            object
                .get("relation")
                .and_then(|item| item.as_str())
                .map(str::to_string),
        ),
        _ => (None, None),
    };

    Ok(ScrollPage {
        scroll_id,
        hits,
        total,
        total_relation,
    })
}

fn retryable_status(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::REQUEST_TIMEOUT
            | StatusCode::TOO_MANY_REQUESTS
            | StatusCode::INTERNAL_SERVER_ERROR
            | StatusCode::BAD_GATEWAY
            | StatusCode::SERVICE_UNAVAILABLE
            | StatusCode::GATEWAY_TIMEOUT
    )
}

#[cfg(test)]
mod tests {
    use super::{
        parse_scroll_page, prepare_search_body, validate_index_pattern, validate_scroll_time,
        write_hits,
    };
    use flate2::read::GzDecoder;
    use flate2::write::GzEncoder;
    use flate2::Compression;
    use serde_json::json;
    use std::io::Read;

    #[test]
    fn sets_size_and_default_sort() {
        let body =
            prepare_search_body(r#"{"_source":["requestId"],"query":{"match_all":{}}}"#, 500)
                .unwrap();
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(value["size"], 500);
        assert_eq!(value["sort"], json!(["_doc"]));
        assert_eq!(value["_source"][0], "requestId");
    }

    #[test]
    fn keeps_user_sort() {
        let body = prepare_search_body(r#"{"sort":[{"requestTime":"desc"}]}"#, 10).unwrap();
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(value["sort"][0]["requestTime"], "desc");
        assert_eq!(value["size"], 10);
    }

    #[test]
    fn rejects_non_object_search_body() {
        assert!(prepare_search_body("[]", 10).is_err());
        assert!(prepare_search_body("", 10).is_err());
    }

    #[test]
    fn rejects_blanket_index_patterns() {
        assert!(validate_index_pattern("*").is_err());
        assert!(validate_index_pattern("_all").is_err());
        assert!(validate_index_pattern("logs-*,*").is_err());
        assert!(validate_index_pattern("").is_err());
        assert!(validate_index_pattern("../secret").is_err());
        assert_eq!(
            validate_index_pattern(" *_gateway_log_72108504_* ").unwrap(),
            "*_gateway_log_72108504_*"
        );
    }

    #[test]
    fn accepts_scroll_units() {
        assert_eq!(validate_scroll_time("10m").unwrap(), "10m");
        assert_eq!(validate_scroll_time(" 30s ").unwrap(), "30s");
        assert!(validate_scroll_time("0m").is_err());
        assert!(validate_scroll_time("2d").is_err());
        assert!(validate_scroll_time("tenm").is_err());
    }

    #[test]
    fn parses_scroll_page_total_object() {
        let page = parse_scroll_page(
            r#"{"_scroll_id":"abc","hits":{"total":{"value":2,"relation":"eq"},"hits":[{"_id":"1"},{"_id":"2"}]}}"#,
        )
        .unwrap();
        assert_eq!(page.scroll_id.as_deref(), Some("abc"));
        assert_eq!(page.hits.len(), 2);
        assert_eq!(page.total, Some(2));
        assert_eq!(page.total_relation.as_deref(), Some("eq"));
    }

    #[test]
    fn gzip_roundtrip_writes_ndjson() {
        let hit = json!({"_index":"logs","_id":"1","_source":{"requestId":"abc"}});
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        write_hits(&mut encoder, &[hit.clone()], false).unwrap();
        let bytes = encoder.finish().unwrap();
        let mut decoder = GzDecoder::new(&bytes[..]);
        let mut text = String::new();
        decoder.read_to_string(&mut text).unwrap();
        assert_eq!(text, format!("{hit}\n"));

        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        write_hits(&mut encoder, &[hit], true).unwrap();
        let bytes = encoder.finish().unwrap();
        let mut decoder = GzDecoder::new(&bytes[..]);
        let mut text = String::new();
        decoder.read_to_string(&mut text).unwrap();
        assert_eq!(text, "{\"requestId\":\"abc\"}\n");
    }
}
