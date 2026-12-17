import { listen } from "@tauri-apps/api/event";
import { save } from "@tauri-apps/plugin-dialog";
import { FormEvent, useEffect, useState } from "react";
import { useConnection } from "../../context/ConnectionContext";
import { esApi, getErrorMessage } from "../../services/esApi";
import type { ExportMatch, ExportProgress, ExportResult } from "../../types/es";
import { formatBytes, formatNumber } from "../../utils/format";
import { Button } from "../common/Button";
import { Field, Switch, TextInput } from "../common/Field";
import { StatusBanner } from "../common/StatusBanner";
import { QueryEditor } from "./QueryEditor";
import {
  compileSearchBody,
  emptyVisualQuery,
  exampleVisualQuery,
  parseSearchBody,
  type VisualQuery,
} from "./searchBody";

const EXAMPLE_SEARCH_BODY = `{
  "_source": ["requestId", "requestTime", "responseCode", "upstreamUrl", "requestBody", "responseBody"],
  "query": {
    "bool": {
      "filter": [
        {
          "range": {
            "requestTime": {
              "gte": "2026-11-01 00:00:00.000",
              "lte": "2026-11-30 23:59:59.999"
            }
          }
        },
        { "term": { "responseCode": "200" } }
      ]
    }
  }
}`;

const DEFAULT_SEARCH_BODY = `{
  "query": { "match_all": {} }
}`;

function formatElapsed(ms: number): string {
  const seconds = Math.max(0, Math.round(ms / 1000));
  const hours = Math.floor(seconds / 3600);
  const minutes = Math.floor((seconds % 3600) / 60);
  const rest = seconds % 60;
  if (hours > 0) {
    return `${hours} 小时 ${minutes} 分 ${rest} 秒`;
  }
  if (minutes > 0) {
    return `${minutes} 分 ${rest} 秒`;
  }
  return `${rest} 秒`;
}

function docsLabel(progress: Pick<ExportProgress, "docsWritten" | "total" | "totalRelation">): string {
  const written = formatNumber(progress.docsWritten);
  if (progress.total == null) {
    return written;
  }
  const total = formatNumber(progress.total);
  if (progress.totalRelation === "gte") {
    return `${written} / 至少 ${total}`;
  }
  return `${written} / ${total}`;
}

export function ExportPanel() {
  const { status } = useConnection();
  const connected = status === "connected";
  const [indexPattern, setIndexPattern] = useState("");
  const [outputPath, setOutputPath] = useState("");
  const [limit, setLimit] = useState(500);
  const [scrollTime, setScrollTime] = useState("10m");
  const [retryAttempts, setRetryAttempts] = useState(10);
  const [retryDelayMs, setRetryDelayMs] = useState(5000);
  const [timeoutMs, setTimeoutMs] = useState(86400000);
  const [queryMode, setQueryMode] = useState<"visual" | "json">("visual");
  const [visualQuery, setVisualQuery] = useState<VisualQuery>(emptyVisualQuery);
  const [searchBody, setSearchBody] = useState(DEFAULT_SEARCH_BODY);
  const [sourceOnly, setSourceOnly] = useState(false);
  const [matched, setMatched] = useState<ExportMatch | null>(null);
  const [progress, setProgress] = useState<ExportProgress | null>(null);
  const [result, setResult] = useState<ExportResult | null>(null);
  const [checking, setChecking] = useState(false);
  const [exporting, setExporting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let active = true;
    void listen<ExportProgress>("export-progress", (event) => {
      setProgress(event.payload);
    }).then((stop) => {
      if (!active) {
        stop();
        return;
      }
      unlisten = stop;
    });
    return () => {
      active = false;
      unlisten?.();
    };
  }, []);

  useEffect(() => {
    if (!connected) {
      setMatched(null);
      setProgress(null);
      setResult(null);
    }
  }, [connected]);

  const busy = checking || exporting;

  async function chooseOutput() {
    const selected = await save({
      title: "导出到 gzip 文件",
      defaultPath: outputPath || "logs_export.json.gz",
      filters: [{ name: "Gzip JSON", extensions: ["gz"] }],
    });
    if (selected) {
      setOutputPath(selected);
    }
  }

  async function checkMatch() {
    setChecking(true);
    setError(null);
    setNotice(null);
    setResult(null);
    try {
      const next = await esApi.previewExport(indexPattern);
      setMatched(next);
      if (next.openCount === 0) {
        setError(
          next.closedCount > 0
            ? `匹配到 ${next.closedCount} 个已关闭索引，没有可导出的开放索引`
            : "没有匹配的索引",
        );
      }
    } catch (err) {
      setMatched(null);
      setError(getErrorMessage(err));
    } finally {
      setChecking(false);
    }
  }

  function resolveSearchBody(): string | null {
    if (queryMode === "json") {
      let parsed: unknown;
      try {
        parsed = JSON.parse(searchBody);
      } catch {
        setError("查询 JSON 无法解析");
        return null;
      }
      if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
        setError("查询 JSON 必须是对象");
        return null;
      }
      return searchBody;
    }
    const compiled = compileSearchBody(visualQuery);
    if (!compiled.ok) {
      setError(compiled.message);
      return null;
    }
    return compiled.json;
  }

  function switchMode(next: "visual" | "json") {
    if (next === queryMode) {
      return;
    }
    if (next === "json") {
      const compiled = compileSearchBody(visualQuery);
      if (!compiled.ok) {
        setError(compiled.message);
        return;
      }
      setSearchBody(compiled.json);
      setError(null);
      setQueryMode("json");
      return;
    }
    const parsed = parseSearchBody(searchBody);
    if (!parsed.ok) {
      setError(parsed.message);
      return;
    }
    setVisualQuery(parsed.query);
    setError(null);
    setQueryMode("visual");
  }

  async function onExport(event: FormEvent) {
    event.preventDefault();
    const body = resolveSearchBody();
    if (!body) {
      return;
    }

    setExporting(true);
    setError(null);
    setNotice(null);
    setResult(null);
    setProgress(null);
    try {
      const next = await esApi.exportData({
        indexPattern: indexPattern.trim(),
        outputPath: outputPath.trim(),
        limit,
        scrollTime: scrollTime.trim(),
        retryAttempts,
        retryDelayMs,
        timeoutMs,
        searchBody: body,
        sourceOnly,
      });
      setResult(next);
      if (next.cancelled) {
        setNotice(
          `导出已取消，未保留文件。已读取 ${formatNumber(next.docsWritten)} 条，用时 ${formatElapsed(next.elapsedMs)}。`,
        );
      } else {
        setNotice(
          `已导出 ${formatNumber(next.docsWritten)} 条到 ${next.outputPath}，压缩后 ${formatBytes(next.outputBytes)}，用时 ${formatElapsed(next.elapsedMs)}。`,
        );
      }
    } catch (err) {
      setError(getErrorMessage(err));
    } finally {
      setExporting(false);
    }
  }

  async function onCancel() {
    try {
      await esApi.cancelExport();
    } catch (err) {
      setError(getErrorMessage(err));
    }
  }

  const live = progress;
  const shownDocs = live ? docsLabel(live) : result ? formatNumber(result.docsWritten) : "0";
  const shownBytes = live?.uncompressedBytes ?? result?.uncompressedBytes ?? 0;

  return (
    <section className="panel panel-fill">
      <div className="panel-header">
        <h2>数据导出</h2>
        <p>
          按索引模式和查询条件 scroll 导出文档，写成一行一条的 JSON，并 gzip 压缩到本地文件。输出可再交给 elasticdump 导入。
        </p>
      </div>

      <div className="export-layout">
        <form className="export-form" onSubmit={(event) => void onExport(event)}>
          {!connected ? <StatusBanner>请先连接集群。</StatusBanner> : null}
          <Field label="索引模式" hint="支持 * 和 ?，例如 *_gateway_log_72108504_*。不能使用单独的 * 或 _all。">
            <TextInput
              value={indexPattern}
              onChange={(event) => {
                setIndexPattern(event.target.value);
                setMatched(null);
              }}
              placeholder="*_gateway_log_72108504_*"
              required
              disabled={!connected || busy}
            />
          </Field>
          <Field label="输出文件" hint="已存在的文件会被覆盖。内容为 gzip 压缩的 NDJSON。">
            <div className="path-row">
              <TextInput
                value={outputPath}
                onChange={(event) => setOutputPath(event.target.value)}
                placeholder="/data/logs_export.json.gz"
                required
                disabled={!connected || busy}
              />
              <Button variant="ghost" onClick={() => void chooseOutput()} disabled={!connected || busy}>
                浏览
              </Button>
            </div>
          </Field>
          <div className="export-params">
            <Field label="批量大小" hint="每批 scroll 条数，对应 elasticdump --limit">
              <TextInput
                type="number"
                min={1}
                max={10000}
                value={limit}
                onChange={(event) => setLimit(Number(event.target.value) || 0)}
                required
                disabled={!connected || busy}
              />
            </Field>
            <Field label="Scroll 保持" hint="例如 10m、30s、1h">
              <TextInput
                value={scrollTime}
                onChange={(event) => setScrollTime(event.target.value)}
                required
                disabled={!connected || busy}
              />
            </Field>
            <Field label="重试次数" hint="网络错误或 429/5xx 时重试">
              <TextInput
                type="number"
                min={0}
                max={20}
                value={retryAttempts}
                onChange={(event) => setRetryAttempts(Number(event.target.value) || 0)}
                required
                disabled={!connected || busy}
              />
            </Field>
            <Field label="重试间隔（毫秒）">
              <TextInput
                type="number"
                min={0}
                max={300000}
                value={retryDelayMs}
                onChange={(event) => setRetryDelayMs(Number(event.target.value) || 0)}
                required
                disabled={!connected || busy}
              />
            </Field>
            <Field label="单次请求超时（毫秒）" hint="86400000 为 24 小时">
              <TextInput
                type="number"
                min={1000}
                value={timeoutMs}
                onChange={(event) => setTimeoutMs(Number(event.target.value) || 0)}
                required
                disabled={!connected || busy}
              />
            </Field>
          </div>
          <QueryEditor
            mode={queryMode}
            visual={visualQuery}
            json={searchBody}
            disabled={busy}
            onMode={switchMode}
            onVisual={setVisualQuery}
            onJson={setSearchBody}
          />
          <Switch
            checked={sourceOnly}
            onChange={setSourceOnly}
            label="仅写入 _source（默认写出完整 hit，含 _index 和 _id）"
            disabled={!connected || busy}
          />
          <div className="button-row wrap">
            <Button type="submit" disabled={!connected || busy}>
              {exporting ? "导出中..." : "开始导出"}
            </Button>
            <Button variant="ghost" onClick={() => void checkMatch()} disabled={!connected || busy}>
              {checking ? "检查中..." : "检查匹配"}
            </Button>
            <Button
              variant="ghost"
              onClick={() => {
                if (queryMode === "visual") {
                  setVisualQuery(exampleVisualQuery());
                  return;
                }
                setSearchBody(EXAMPLE_SEARCH_BODY);
              }}
              disabled={busy}
            >
              填入示例查询
            </Button>
            {exporting ? (
              <Button variant="danger" onClick={() => void onCancel()}>
                取消导出
              </Button>
            ) : null}
          </div>
        </form>

        <div className="export-status">
          {notice ? <StatusBanner tone="success">{notice}</StatusBanner> : null}
          {error ? <StatusBanner tone="error">{error}</StatusBanner> : null}
          <div className="export-stats">
            <div className="export-stat">
              <span>开放索引</span>
              <strong>{formatNumber(live?.openIndices ?? matched?.openCount ?? result?.openIndices ?? 0)}</strong>
            </div>
            <div className="export-stat">
              <span>已导出文档</span>
              <strong>{shownDocs}</strong>
            </div>
            <div className="export-stat">
              <span>{result && !result.cancelled ? "压缩后" : "未压缩"}</span>
              <strong>
                {formatBytes(result && !result.cancelled ? result.outputBytes : shownBytes)}
              </strong>
            </div>
          </div>
          {live?.lastIndex ? <p className="muted">当前索引 {live.lastIndex}</p> : null}
          {matched ? (
            <>
              <p className="muted">
                开放索引 {formatNumber(matched.openCount)} 个，目录文档约 {formatNumber(matched.openDocs)} 条（未套用查询条件）。
                {matched.closedCount > 0
                  ? ` 另有 ${formatNumber(matched.closedCount)} 个已关闭索引不会导出。`
                  : ""}
              </p>
              {matched.sample.length > 0 ? (
                <ul className="export-sample">
                  {matched.sample.map((name) => (
                    <li key={name}>{name}</li>
                  ))}
                </ul>
              ) : null}
              {matched.truncated ? <p className="muted">仅展示前 {matched.sample.length} 个索引。</p> : null}
            </>
          ) : (
            <p className="muted">先检查匹配，或直接开始导出。导出在后台 scroll，切换页签不会中断。</p>
          )}
        </div>
      </div>
    </section>
  );
}
