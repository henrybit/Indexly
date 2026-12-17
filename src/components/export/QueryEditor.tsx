import type { ClauseKind, QueryClause, VisualQuery } from "./searchBody";
import { Button } from "../common/Button";
import { Select, TextArea, TextInput } from "../common/Field";

type QueryMode = "visual" | "json";

type QueryEditorProps = {
  mode: QueryMode;
  visual: VisualQuery;
  json: string;
  disabled: boolean;
  onMode: (mode: QueryMode) => void;
  onVisual: (visual: VisualQuery) => void;
  onJson: (json: string) => void;
};

const KIND_OPTIONS: { id: ClauseKind; label: string }[] = [
  { id: "term", label: "精确匹配" },
  { id: "terms", label: "多值匹配" },
  { id: "range", label: "范围" },
  { id: "match", label: "全文匹配" },
  { id: "wildcard", label: "通配" },
  { id: "exists", label: "字段存在" },
];

export function QueryEditor({
  mode,
  visual,
  json,
  disabled,
  onMode,
  onVisual,
  onJson,
}: QueryEditorProps) {
  function updateClause(id: string, patch: Partial<QueryClause>) {
    onVisual({
      ...visual,
      clauses: visual.clauses.map((clause) => (clause.id === id ? { ...clause, ...patch } : clause)),
    });
  }

  function removeClause(id: string) {
    onVisual({ ...visual, clauses: visual.clauses.filter((clause) => clause.id !== id) });
  }

  function addClause() {
    onVisual({
      ...visual,
      clauses: [
        ...visual.clauses,
        { id: crypto.randomUUID(), kind: "term", field: "", value: "", gte: "", lte: "" },
      ],
    });
  }

  return (
    <div className="field">
      <div className="query-head">
        <span className="field-label">查询条件</span>
        <div className="content-tabs" role="tablist" aria-label="查询配置方式">
          <button
            type="button"
            role="tab"
            aria-selected={mode === "visual"}
            className={`content-tab ${mode === "visual" ? "is-active" : ""}`}
            disabled={disabled}
            onClick={() => onMode("visual")}
          >
            可视化
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={mode === "json"}
            className={`content-tab ${mode === "json" ? "is-active" : ""}`}
            disabled={disabled}
            onClick={() => onMode("json")}
          >
            JSON
          </button>
        </div>
      </div>
      {mode === "json" ? (
        <>
          <TextArea
            value={json}
            onChange={(event) => onJson(event.target.value)}
            spellCheck={false}
            required
            disabled={disabled}
            aria-label="查询 JSON"
          />
          <span className="field-hint">
            对应 elasticdump --searchBody。批量大小会写入 size；未指定 sort 时使用 _doc。
          </span>
        </>
      ) : (
        <>
          <label className="field">
            <span className="field-label">返回字段</span>
            <TextInput
              value={visual.sourceFields}
              onChange={(event) => onVisual({ ...visual, sourceFields: event.target.value })}
              placeholder="requestId, requestTime, responseCode"
              disabled={disabled}
            />
            <span className="field-hint">用逗号分隔，留空则返回全部字段。</span>
          </label>
          <div className="query-clauses">
            {visual.clauses.length === 0 ? (
              <p className="muted">没有筛选条件时匹配全部文档。</p>
            ) : (
              visual.clauses.map((clause) => (
                <div className="query-clause" key={clause.id}>
                  <div className="query-clause-row">
                    <Select
                      value={clause.kind}
                      disabled={disabled}
                      aria-label="条件类型"
                      onChange={(event) =>
                        updateClause(clause.id, { kind: event.target.value as ClauseKind })
                      }
                    >
                      {KIND_OPTIONS.map((option) => (
                        <option key={option.id} value={option.id}>
                          {option.label}
                        </option>
                      ))}
                    </Select>
                    <TextInput
                      value={clause.field}
                      onChange={(event) => updateClause(clause.id, { field: event.target.value })}
                      placeholder="字段名"
                      aria-label="字段名"
                      disabled={disabled}
                    />
                    <Button
                      variant="ghost"
                      className="btn-compact"
                      onClick={() => removeClause(clause.id)}
                      disabled={disabled}
                    >
                      删除
                    </Button>
                  </div>
                  {clause.kind === "range" ? (
                    <div className="query-clause-range">
                      <TextInput
                        value={clause.gte}
                        onChange={(event) => updateClause(clause.id, { gte: event.target.value })}
                        placeholder="gte，例如 2026-11-01 00:00:00.000"
                        aria-label="范围起点"
                        disabled={disabled}
                      />
                      <TextInput
                        value={clause.lte}
                        onChange={(event) => updateClause(clause.id, { lte: event.target.value })}
                        placeholder="lte，例如 2026-11-30 23:59:59.999"
                        aria-label="范围终点"
                        disabled={disabled}
                      />
                    </div>
                  ) : null}
                  {clause.kind !== "range" && clause.kind !== "exists" ? (
                    <TextInput
                      value={clause.value}
                      onChange={(event) => updateClause(clause.id, { value: event.target.value })}
                      placeholder={clause.kind === "terms" ? "多个值用逗号分隔" : "取值"}
                      aria-label="取值"
                      disabled={disabled}
                    />
                  ) : null}
                </div>
              ))
            )}
          </div>
          <div>
            <Button variant="ghost" onClick={addClause} disabled={disabled}>
              添加条件
            </Button>
          </div>
          <span className="field-hint">
            条件之间是 AND，会生成 bool.filter。取值按字符串写入。更复杂的查询请切换到 JSON。
          </span>
        </>
      )}
    </div>
  );
}
