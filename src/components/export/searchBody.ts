export type ClauseKind = "term" | "terms" | "match" | "wildcard" | "range" | "exists";

export type QueryClause = {
  id: string;
  kind: ClauseKind;
  field: string;
  value: string;
  gte: string;
  lte: string;
};

export type VisualQuery = {
  sourceFields: string;
  clauses: QueryClause[];
};

type CompileResult = { ok: true; json: string } | { ok: false; message: string };
type ParseResult = { ok: true; query: VisualQuery } | { ok: false; message: string };

const CLAUSE_KINDS: ClauseKind[] = ["term", "terms", "match", "wildcard", "range", "exists"];

export function emptyClause(kind: ClauseKind = "term"): QueryClause {
  return { id: crypto.randomUUID(), kind, field: "", value: "", gte: "", lte: "" };
}

export function emptyVisualQuery(): VisualQuery {
  return { sourceFields: "", clauses: [] };
}

export function exampleVisualQuery(): VisualQuery {
  return {
    sourceFields: "requestId, requestTime, responseCode, upstreamUrl, requestBody, responseBody",
    clauses: [
      {
        id: crypto.randomUUID(),
        kind: "range",
        field: "requestTime",
        value: "",
        gte: "2026-11-01 00:00:00.000",
        lte: "2026-11-30 23:59:59.999",
      },
      {
        id: crypto.randomUUID(),
        kind: "term",
        field: "responseCode",
        value: "200",
        gte: "",
        lte: "",
      },
    ],
  };
}

export function compileSearchBody(visual: VisualQuery): CompileResult {
  try {
    const body: Record<string, unknown> = {};
    const fields = splitList(visual.sourceFields);
    if (fields.length > 0) {
      body._source = fields;
    }
    body.query =
      visual.clauses.length === 0
        ? { match_all: {} }
        : { bool: { filter: visual.clauses.map(compileClause) } };
    return { ok: true, json: JSON.stringify(body, null, 2) };
  } catch (error) {
    return { ok: false, message: error instanceof Error ? error.message : "查询条件无效" };
  }
}

export function parseSearchBody(raw: string): ParseResult {
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return { ok: false, message: "查询 JSON 无法解析，不能切换到可视化" };
  }
  if (!isRecord(parsed)) {
    return { ok: false, message: "查询 JSON 必须是对象，不能切换到可视化" };
  }

  const extra = Object.keys(parsed).filter((key) => key !== "_source" && key !== "query");
  if (extra.length > 0) {
    return {
      ok: false,
      message: `可视化模式不能表示 ${extra.join("、")}，请留在 JSON 模式`,
    };
  }

  const source = readSource(parsed._source);
  if (!source.ok) {
    return source;
  }
  const sourceFields = source.fields;

  if (parsed.query === undefined) {
    return { ok: true, query: { sourceFields, clauses: [] } };
  }
  if (!isRecord(parsed.query)) {
    return { ok: false, message: "query 格式无法用可视化表示" };
  }

  if ("match_all" in parsed.query) {
    if (Object.keys(parsed.query).length !== 1) {
      return { ok: false, message: "query 格式无法用可视化表示" };
    }
    return { ok: true, query: { sourceFields, clauses: [] } };
  }

  if (!isRecord(parsed.query.bool) || Object.keys(parsed.query).length !== 1) {
    return { ok: false, message: "可视化模式只支持 match_all 或 bool.filter" };
  }
  const boolKeys = Object.keys(parsed.query.bool).filter((key) => key !== "filter");
  if (boolKeys.length > 0 || !Array.isArray(parsed.query.bool.filter)) {
    return { ok: false, message: "可视化模式只支持 bool.filter 里的条件" };
  }

  const clauses: QueryClause[] = [];
  for (const item of parsed.query.bool.filter) {
    const clause = readClause(item);
    if (typeof clause === "string") {
      return { ok: false, message: clause };
    }
    clauses.push(clause);
  }
  return { ok: true, query: { sourceFields, clauses } };
}

function compileClause(clause: QueryClause): Record<string, unknown> {
  const field = clause.field.trim();
  if (!field) {
    throw new Error("筛选条件缺少字段名");
  }
  if (clause.kind === "exists") {
    return { exists: { field } };
  }
  if (clause.kind === "range") {
    const range: Record<string, string> = {};
    if (clause.gte.trim()) {
      range.gte = clause.gte.trim();
    }
    if (clause.lte.trim()) {
      range.lte = clause.lte.trim();
    }
    if (Object.keys(range).length === 0) {
      throw new Error(`字段 ${field} 的范围至少填写一端`);
    }
    return { range: { [field]: range } };
  }
  if (clause.kind === "terms") {
    const values = splitList(clause.value);
    if (values.length === 0) {
      throw new Error(`字段 ${field} 缺少取值`);
    }
    return { terms: { [field]: values } };
  }
  if (!clause.value.trim()) {
    throw new Error(`字段 ${field} 缺少取值`);
  }
  return { [clause.kind]: { [field]: clause.value } };
}

function readSource(value: unknown): { ok: true; fields: string } | { ok: false; message: string } {
  if (value === undefined) {
    return { ok: true, fields: "" };
  }
  if (!Array.isArray(value) || value.some((item) => typeof item !== "string")) {
    return { ok: false, message: "_source 需要是字段名数组，不能切换到可视化" };
  }
  return { ok: true, fields: value.join(", ") };
}

function readClause(value: unknown): QueryClause | string {
  if (!isRecord(value)) {
    return "有筛选条件无法用可视化表示";
  }
  const keys = Object.keys(value);
  if (keys.length !== 1 || !isClauseKind(keys[0])) {
    return "可视化模式只支持 term、terms、match、wildcard、range、exists";
  }
  const kind = keys[0];
  const body = value[kind];
  if (kind === "exists") {
    if (!isRecord(body) || typeof body.field !== "string" || Object.keys(body).length !== 1) {
      return "exists 条件无法用可视化表示";
    }
    return { ...emptyClause("exists"), field: body.field };
  }
  if (!isRecord(body) || Object.keys(body).length !== 1) {
    return "有筛选条件无法用可视化表示";
  }
  const field = Object.keys(body)[0];
  const raw = body[field];
  if (kind === "range") {
    return readRange(field, raw);
  }
  if (kind === "terms") {
    if (!Array.isArray(raw) || raw.some((item) => !isScalar(item))) {
      return "terms 条件无法用可视化表示";
    }
    return { ...emptyClause("terms"), field, value: raw.map(String).join(", ") };
  }
  if (kind === "match" && isRecord(raw) && isScalar(raw.query) && Object.keys(raw).length === 1) {
    return { ...emptyClause("match"), field, value: String(raw.query) };
  }
  if (!isScalar(raw)) {
    return "有筛选条件无法用可视化表示";
  }
  return { ...emptyClause(kind), field, value: String(raw) };
}

function readRange(field: string, raw: unknown): QueryClause | string {
  if (!isRecord(raw)) {
    return "range 条件无法用可视化表示";
  }
  const keys = Object.keys(raw);
  if (keys.length === 0 || keys.some((key) => key !== "gte" && key !== "lte")) {
    return "可视化模式的范围只支持 gte 和 lte";
  }
  if (keys.some((key) => !isScalar(raw[key]))) {
    return "range 条件无法用可视化表示";
  }
  return {
    ...emptyClause("range"),
    field,
    gte: raw.gte === undefined ? "" : String(raw.gte),
    lte: raw.lte === undefined ? "" : String(raw.lte),
  };
}

function splitList(value: string): string[] {
  return value
    .split(/[,，\n]/)
    .map((item) => item.trim())
    .filter(Boolean);
}

function isClauseKind(value: string): value is ClauseKind {
  return CLAUSE_KINDS.some((kind) => kind === value);
}

function isScalar(value: unknown): value is string | number | boolean {
  return typeof value === "string" || typeof value === "number" || typeof value === "boolean";
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return Boolean(value) && typeof value === "object" && !Array.isArray(value);
}
