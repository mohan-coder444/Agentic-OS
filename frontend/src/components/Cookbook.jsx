import { useCallback, useEffect, useRef, useState } from "react";
import {
  HiOutlineArrowDownTray,
  HiOutlineArrowPath,
  HiOutlineArrowTopRightOnSquare,
  HiOutlineCheckCircle,
  HiOutlineCloudArrowDown,
  HiOutlineCpuChip,
  HiOutlineExclamationTriangle,
  HiOutlineMagnifyingGlass,
  HiOutlinePlay,
  HiOutlineXMark,
} from "react-icons/hi2";
import api from "../axios";
import DownloadsTab from "./DownloadsTab";
import RunningTab from "./RunningTab";
import ConfigureModal from "./ConfigureModal";
import {
  Badge,
  Button,
  EmptyState,
  IconButton,
  Input,
  Segmented,
  Select,
  Skeleton,
  cx,
} from "../ui/primitives";
import {
  createLatestGuard,
  downloadJobPath,
  downloadedPath,
  servePath,
} from "../ui/cookbookModels";

const USE_CASES = ["", "general", "coding", "chat", "reasoning", "multimodal", "embedding"];
const QUANTS = ["", "Q4_K_M", "Q8_0", "Q6_K", "Q5_K_M", "BF16", "FP8", "AWQ-4bit", "GPTQ-Int4"];
const SORTS = ["score", "vram", "speed", "params", "context"];

const FIT_STYLE = {
  perfect: { text: "text-ok", dot: "bg-ok" },
  good: { text: "text-brass", dot: "bg-brass" },
  marginal: { text: "text-warn", dot: "bg-warn" },
  too_tight: { text: "text-danger", dot: "bg-danger" },
};

const TABS = [
  { value: "scan", label: "Scan", icon: HiOutlineMagnifyingGlass },
  { value: "running", label: "Running", icon: HiOutlinePlay },
  { value: "downloads", label: "Downloads", icon: HiOutlineCloudArrowDown },
];

function shortName(name) {
  return name?.split("/").pop() || name || "?";
}

function Fit({ level }) {
  const style = FIT_STYLE[level] || { text: "text-subtle", dot: "bg-subtle" };
  const label = (level || "unknown").replace("_", " ");
  return (
    <span className={cx("inline-flex items-center gap-1.5 text-[11px] font-medium capitalize", style.text)}>
      <span className={cx("h-1.5 w-1.5 shrink-0 rounded-full", style.dot)} aria-hidden="true" />
      {label}
    </span>
  );
}

function Stat({ label, value, mono = true, className }) {
  return (
    <div className={cx("rounded-xl border border-line bg-surface px-3 py-2.5", className)}>
      <div className="text-[9.5px] uppercase tracking-[0.12em] text-subtle">{label}</div>
      <div className={cx("mt-1 truncate text-[12.5px] text-ink", mono && "mono")} title={value}>
        {value}
      </div>
    </div>
  );
}

export default function Cookbook() {
  const [tab, setTab] = useState("scan");
  const [system, setSystem] = useState(null);
  const [models, setModels] = useState([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState("");
  const [search, setSearch] = useState("");
  const [useCase, setUseCase] = useState("");
  const [quant, setQuant] = useState("");
  const [sort, setSort] = useState("score");
  const [expanded, setExpanded] = useState(null);
  const [include, setInclude] = useState("*Q4_K_M*");
  const [job, setJob] = useState(null);
  const [cached, setCached] = useState(new Set());
  const [served, setServed] = useState([]);
  const [activeModel, setActiveModel] = useState("");
  const [serveLoading, setServeLoading] = useState(false);
  const [downloads, setDownloads] = useState([]);
  const [storageBytes, setStorageBytes] = useState(0);
  const [tokenOk, setTokenOk] = useState(true);
  const [loadedMap, setLoadedMap] = useState({});
  const [schema, setSchema] = useState(null);
  const [configuring, setConfiguring] = useState(null);
  const [cfgForm, setCfgForm] = useState(null);
  const [cfgCmd, setCfgCmd] = useState("");
  const pollRef = useRef(null);
  const dlWatchRef = useRef(null);
  const previewGuardRef = useRef(null);
  if (!previewGuardRef.current) previewGuardRef.current = createLatestGuard();
  const previewGuard = previewGuardRef.current;
  const configGuardRef = useRef(null);
  if (!configGuardRef.current) configGuardRef.current = createLatestGuard();
  const configGuard = configGuardRef.current;

  const fetchModels = useCallback(
    async (fresh = false) => {
      setLoading(true);
      setError("");
      try {
        const params = { limit: 80, sort };
        if (search.trim()) params.search = search.trim();
        if (useCase) params.use_case = useCase;
        if (quant) params.quant = quant;
        if (fresh) params.fresh = 1;
        const [sysRes, modRes, cacheRes] = await Promise.all([
          api.get("/cookbook/system", { params: fresh ? { fresh: 1 } : {} }),
          api.get("/cookbook/models", { params }),
          api.get("/cookbook/cached").catch(() => ({ data: { models: [] } })),
        ]);
        setSystem(sysRes.data);
        setModels(modRes.data.models || []);
        if (modRes.data.error) setError(modRes.data.error);
        setCached(new Set((cacheRes.data.models || []).map((m) => m.repo_id)));
      } catch (e) {
        setError(e.response?.data?.detail || e.message || "Cookbook service unreachable");
      } finally {
        setLoading(false);
      }
    },
    [search, useCase, quant, sort]
  );

  useEffect(() => {
    fetchModels();
    return () => clearInterval(pollRef.current);
  }, [fetchModels]);

  const pollJob = (jobId) => {
    clearInterval(pollRef.current);
    pollRef.current = setInterval(async () => {
      try {
        const r = await api.get(downloadJobPath(jobId));
        setJob(r.data);
        if (r.data.status === "done" || r.data.status === "error") {
          clearInterval(pollRef.current);
          const c = await api.get("/cookbook/cached").catch(() => null);
          if (c) setCached(new Set((c.data.models || []).map((m) => m.repo_id)));
          if (r.data.ollama_name) fetchServe();
        }
      } catch {
        clearInterval(pollRef.current);
      }
    }, 3000);
  };

  const startDownload = async (repoId, includeOverride) => {
    setJob({ status: "queued", repo_id: repoId, kind: "download" });
    setError("");
    try {
      const r = await api.post("/cookbook/download", {
        repo_id: repoId,
        include: includeOverride ?? include ?? undefined,
      });
      setJob({ job_id: r.data.job_id, repo_id: repoId, status: "queued", kind: "download" });
      pollJob(r.data.job_id);
      watchDownloads();
    } catch (e) {
      const msg = e.response?.data?.detail || e.message;
      setJob({ status: "error", repo_id: repoId, error: msg });
      setError(msg);
    }
  };

  const fetchServe = useCallback(async () => {
    setServeLoading(true);
    try {
      const [sRes, aRes, rRes] = await Promise.all([
        api.get("/cookbook/serve/models"),
        api.get("/cookbook/serve/active").catch(() => ({ data: {} })),
        api.get("/cookbook/serve/running").catch(() => ({ data: { models: [] } })),
      ]);
      setServed(sRes.data.models || []);
      setActiveModel(aRes.data?.name || "");
      const lm = {};
      for (const m of rRes.data.models || []) lm[m.name] = m;
      setLoadedMap(lm);
    } catch {
      setServed([]);
    } finally {
      setServeLoading(false);
    }
  }, []);

  const fetchDownloads = useCallback(async () => {
    try {
      const [dRes, cRes] = await Promise.all([
        api.get("/cookbook/downloads"),
        api.get("/cookbook/cached").catch(() => ({ data: { models: [] } })),
      ]);
      setDownloads(dRes.data.jobs || []);
      setTokenOk(dRes.data.hf_token_configured !== false);
      setStorageBytes((cRes.data.models || []).reduce((s, m) => s + (m.size_bytes || 0), 0));
      return dRes.data.jobs || [];
    } catch {
      return [];
    }
  }, []);

  const watchDownloads = useCallback(() => {
    fetchDownloads();
    clearInterval(dlWatchRef.current);
    dlWatchRef.current = setInterval(async () => {
      const jobs = await fetchDownloads();
      if (!jobs.some((j) => !["done", "error", "cancelled"].includes(j.status))) {
        clearInterval(dlWatchRef.current);
      }
    }, 2000);
  }, [fetchDownloads]);

  const startServe = async (repoId) => {
    setJob({ status: "queued", repo_id: repoId, kind: "serve" });
    try {
      const r = await api.post("/cookbook/serve", { repo_id: repoId });
      setJob({ job_id: r.data.job_id, repo_id: repoId, status: "queued", kind: "serve" });
      pollJob(r.data.job_id);
    } catch (e) {
      setJob({ status: "error", repo_id: repoId, error: e.response?.data?.detail || e.message });
    }
  };

  // Open, save and close share one guard: only the newest of them may touch the modal state.
  const openConfigure = async (name) => {
    previewGuard.invalidate();
    const ticket = configGuard.begin();
    try {
      const [sRes, cRes] = await Promise.all([
        api.get("/cookbook/serve/options/schema").catch(() => ({ data: null })),
        api.get(servePath(name, "/config")),
      ]);
      if (!configGuard.isCurrent(ticket)) return;
      if (sRes.data) setSchema(sRes.data);
      const cfg = cRes.data;
      const saved = cfg.options || {};
      const enabled = {};
      for (const k of Object.keys(saved)) enabled[k] = true;
      const backend = cfg.backend || "ollama";
      setCfgForm({
        backend,
        savedBackend: backend,
        port: cfg.port || 8000,
        enabled,
        values: { ...saved },
      });
      previewGuard.invalidate();
      setCfgCmd("");
      setConfiguring(name);
    } catch (e) {
      if (configGuard.isCurrent(ticket)) setError(e.response?.data?.detail || e.message);
    }
  };

  const saveConfigure = async () => {
    if (!configuring || !cfgForm) return;
    previewGuard.invalidate();
    const ticket = configGuard.begin();
    const options = {};
    for (const [k, on] of Object.entries(cfgForm.enabled)) {
      if (on) options[k] = cfgForm.values[k];
    }
    try {
      const r = await api.post(servePath(configuring, "/config"), {
        backend: cfgForm.backend,
        port: cfgForm.port,
        options,
      });
      // The save reached the server, so the list refreshes even if the modal moved on.
      fetchServe();
      if (!configGuard.isCurrent(ticket)) return;
      if (r.data.rejected?.length) setError(`Unknown flags ignored: ${r.data.rejected.join(", ")}`);
      setConfiguring(null);
    } catch (e) {
      if (configGuard.isCurrent(ticket)) setError(e.response?.data?.detail || e.message);
    }
  };

  const closeConfigure = () => {
    previewGuard.invalidate();
    configGuard.invalidate();
    setConfiguring(null);
  };
  // A response only applies while no backend or port change, close or newer request came after it.
  const previewCommand = async (clear) => {
    if (clear === "") {
      previewGuard.invalidate();
      setCfgCmd("");
      return;
    }
    if (!configuring || !cfgForm) return;
    const ticket = previewGuard.begin();
    try {
      const r = await api.get(servePath(configuring, "/command"), {
        params: { backend: cfgForm.backend, port: cfgForm.port },
      });
      if (previewGuard.isCurrent(ticket)) setCfgCmd(r.data.command);
    } catch (e) {
      if (previewGuard.isCurrent(ticket)) setError(e.response?.data?.detail || e.message);
    }
  };

  const useInChat = async (name) => {
    try {
      await api.post("/cookbook/serve/active", { name });
      setActiveModel(name);
    } catch (e) {
      setError(e.response?.data?.detail || e.message);
    }
  };

  const stopDownload = async (jobId) => {
    try {
      await api.post(downloadJobPath(jobId, "/cancel"));
      fetchDownloads();
    } catch (e) {
      setError(e.response?.data?.detail || e.message);
    }
  };

  const deleteDownloaded = async (repoId) => {
    try {
      await api.delete(downloadedPath(repoId));
      fetchDownloads();
      const c = await api.get("/cookbook/cached").catch(() => null);
      if (c) setCached(new Set((c.data.models || []).map((m) => m.repo_id)));
    } catch (e) {
      setError(e.response?.data?.detail || e.message);
    }
  };

  const stopServed = async (name) => {
    try {
      await api.post(servePath(name, "/stop"));
      fetchServe();
    } catch (e) {
      setError(e.response?.data?.detail || e.message);
    }
  };

  const startServed = async (name) => {
    try {
      await api.post(servePath(name, "/start"));
      fetchServe();
    } catch (e) {
      setError(e.response?.data?.detail || e.message);
    }
  };

  const removeServed = async (name) => {
    try {
      await api.delete(servePath(name));
      if (activeModel === name) setActiveModel("");
      fetchServe();
    } catch (e) {
      setError(e.response?.data?.detail || e.message);
    }
  };

  useEffect(() => {
    if (tab !== "downloads") return undefined;
    watchDownloads();
    return () => clearInterval(dlWatchRef.current);
  }, [tab, watchDownloads]);

  return (
    <div className="h-full overflow-y-auto bg-bg">
      <div className="mx-auto flex w-full max-w-6xl flex-col gap-5 px-4 py-6 sm:px-6">
        <div className="flex flex-wrap items-end justify-between gap-4">
          <div className="min-w-0">
            <p className="micro">Local models</p>
            <h1 className="mt-1.5 font-display text-[34px] leading-none tracking-[-0.015em] text-ink">
              Cookbook
            </h1>
            <p className="mt-2 max-w-lg text-[12.5px] leading-relaxed text-muted">
              Scan this machine, see which models fit its VRAM, then download and run one without
              leaving the app.
            </p>
          </div>

          <div className="flex flex-wrap items-center gap-2">
            <Segmented
              label="Cookbook sections"
              options={TABS}
              value={tab}
              onChange={(value) => {
                setTab(value);
                if (value === "running") fetchServe();
                if (value === "downloads") fetchDownloads();
              }}
            />
            <Button
              variant="secondary"
              size="sm"
              icon={HiOutlineArrowPath}
              aria-label="Rescan this machine"
              title="Rescan this machine"
              onClick={() => fetchModels(true)}
            >
              <span className="hidden sm:inline">Rescan</span>
            </Button>
          </div>
        </div>

        {error && (
          <div
            className="flex items-start gap-2 rounded-lg border border-line bg-surface px-3 py-2 text-[12px] text-danger"
            role="alert"
          >
            <HiOutlineExclamationTriangle className="mt-0.5 h-4 w-4 shrink-0" aria-hidden="true" />
            <span className="min-w-0 flex-1 break-words">{error}</span>
            <IconButton label="Dismiss error" size="xs" onClick={() => setError("")}>
              <HiOutlineXMark className="h-3.5 w-3.5" />
            </IconButton>
          </div>
        )}

        {tab === "running" ? (
          <RunningTab
            served={served}
            loadedMap={loadedMap}
            activeModel={activeModel}
            serveLoading={serveLoading}
            onStart={startServed}
            onStop={stopServed}
            onConfigure={openConfigure}
            onUseInChat={useInChat}
            onRemove={removeServed}
          />
        ) : tab === "downloads" ? (
          <DownloadsTab
            downloads={downloads}
            storageBytes={storageBytes}
            tokenOk={tokenOk}
            onRefresh={fetchDownloads}
            onStop={stopDownload}
            onDelete={deleteDownloaded}
            onDownload={(repo, filter) => {
              setTab("downloads");
              startDownload(repo, filter);
            }}
          />
        ) : (
          <>
            {system && (
              <div className="grid grid-cols-2 gap-2 lg:grid-cols-4">
                <Stat label="GPU" value={system.gpu_name || "No GPU detected"} mono={false} className="col-span-2 lg:col-span-1" />
                <Stat label="VRAM" value={system.gpu_vram_gb > 0 ? `${system.gpu_vram_gb} GB` : "—"} />
                <Stat
                  label="RAM"
                  value={`${system.available_ram_gb} / ${system.total_ram_gb} GB`}
                />
                <Stat
                  label="CPU · backend"
                  value={`${system.cpu_cores} cores · ${system.backend}`}
                  mono={false}
                  className="col-span-2 lg:col-span-1"
                />
              </div>
            )}

            <div className="flex flex-wrap items-center gap-2">
              <div className="relative min-w-[180px] flex-1">
                <HiOutlineMagnifyingGlass
                  className="pointer-events-none absolute left-3 top-1/2 h-4 w-4 -translate-y-1/2 text-subtle"
                  aria-hidden="true"
                />
                <Input
                  value={search}
                  onChange={(e) => setSearch(e.target.value)}
                  onKeyDown={(e) => e.key === "Enter" && fetchModels()}
                  placeholder="Search models…"
                  aria-label="Search models"
                  className="pl-9"
                />
              </div>
              <Select value={useCase} onChange={(e) => setUseCase(e.target.value)} className="w-[132px]">
                {USE_CASES.map((u) => (
                  <option key={u} value={u}>
                    {u || "All uses"}
                  </option>
                ))}
              </Select>
              <Select value={quant} onChange={(e) => setQuant(e.target.value)} className="w-[132px]">
                {QUANTS.map((q) => (
                  <option key={q} value={q}>
                    {q || "All quants"}
                  </option>
                ))}
              </Select>
              <Select value={sort} onChange={(e) => setSort(e.target.value)} className="w-[132px]">
                {SORTS.map((s) => (
                  <option key={s} value={s}>
                    Sort: {s}
                  </option>
                ))}
              </Select>
              <Button variant="primary" onClick={() => fetchModels()}>
                Search
              </Button>
            </div>

            {job && (
              <div className="flex flex-wrap items-center gap-2 rounded-lg border border-line bg-surface px-3 py-2 text-[11.5px]">
                <Badge tone={job.kind === "serve" ? "brass" : "neutral"}>
                  {job.kind === "serve" ? "Run" : "Download"}
                </Badge>
                <span className="mono min-w-0 max-w-[45%] truncate text-muted">{job.repo_id}</span>
                {job.ollama_name && (
                  <span className="text-subtle">
                    → <span className="mono text-ok">{job.ollama_name}</span>
                  </span>
                )}
                <span className="flex-1" />
                <span className={cx("font-medium", job.status === "error" ? "text-danger" : "text-brass")}>
                  {job.status}
                </span>
                {job.error && (
                  <span className="w-full break-words text-[11px] text-danger">{job.error}</span>
                )}
              </div>
            )}

            <div className="overflow-hidden rounded-xl border border-line bg-surface">
              <div className="hidden grid-cols-[92px_1fr_64px_78px_72px_52px_72px_54px] gap-2 border-b border-line bg-surface2 px-3 py-2 text-[9.5px] uppercase tracking-[0.1em] text-subtle md:grid">
                <span>Fit</span>
                <span>Model</span>
                <span className="text-right">Params</span>
                <span>Quant</span>
                <span className="text-right">VRAM</span>
                <span className="text-right">Ctx</span>
                <span className="text-right">Speed</span>
                <span className="text-right">Score</span>
              </div>

              {loading ? (
                <div className="flex flex-col gap-px p-2">
                  {Array.from({ length: 7 }).map((_, i) => (
                    <div
                      key={i}
                      className="grid grid-cols-[86px_1fr_58px] items-center gap-2 px-1 py-2.5 md:grid-cols-[92px_1fr_64px_78px_72px_52px_72px_54px]"
                    >
                      <Skeleton className="h-3 w-16" />
                      <Skeleton className="h-3 w-full max-w-[220px]" />
                      <Skeleton className="ml-auto h-3 w-10" />
                      <Skeleton className="hidden h-3 w-14 md:block" />
                      <Skeleton className="ml-auto hidden h-3 w-10 md:block" />
                      <Skeleton className="ml-auto hidden h-3 w-6 md:block" />
                      <Skeleton className="ml-auto hidden h-3 w-10 md:block" />
                      <Skeleton className="ml-auto hidden h-3 w-7 md:block" />
                    </div>
                  ))}
                </div>
              ) : models.length === 0 ? (
                <EmptyState
                  icon={HiOutlineCpuChip}
                  title="No models match"
                  body="Clear a filter or rescan the hardware to pull a fresh list."
                />
              ) : (
                models.map((m) => {
                  const isOpen = expanded === m.name;
                  const ctx = m.context >= 1024 ? `${Math.round(m.context / 1024)}k` : m.context;
                  const speed = m.speed_tps > 0 ? `${Math.round(m.speed_tps)} t/s` : "?";
                  return (
                    <div key={m.name + m.quant} className="border-t border-line first:border-t-0">
                      <button
                        type="button"
                        data-testid="model-row"
                        onClick={() => setExpanded(isOpen ? null : m.name)}
                        aria-expanded={isOpen}
                        className={cx(
                          "grid w-full grid-cols-[86px_1fr_58px] items-center gap-2 px-3 py-2.5 text-left transition-colors md:grid-cols-[92px_1fr_64px_78px_72px_52px_72px_54px]",
                          isOpen ? "bg-surface2" : "hover:bg-surface2"
                        )}
                      >
                        <Fit level={m.fit_level} />
                        <span className="flex min-w-0 items-center gap-1.5">
                          <span className="truncate text-[12.5px] font-medium text-ink">
                            {shortName(m.name)}
                          </span>
                          {cached.has(m.name) && (
                            <HiOutlineCheckCircle
                              className="h-3 w-3 shrink-0 text-ok"
                              aria-label="Downloaded"
                              title="Downloaded"
                            />
                          )}
                          {m.is_moe && <Badge>MoE</Badge>}
                        </span>
                        <span className="mono text-right text-[11.5px] text-muted">
                          {m.parameter_count || "?"}
                        </span>
                        <span className="hidden truncate text-[11.5px] text-muted md:block" title={m.quant}>
                          {m.quant}
                        </span>
                        <span className="mono hidden text-right text-[11.5px] text-ink md:block">
                          {m.required_gb?.toFixed(1)}G
                        </span>
                        <span className="mono hidden text-right text-[11.5px] text-muted md:block">
                          {ctx}
                        </span>
                        <span className="mono hidden text-right text-[11.5px] text-muted md:block">
                          {speed}
                        </span>
                        <span className="mono hidden text-right text-[11.5px] font-medium text-ink md:block">
                          {m.score?.toFixed(1)}
                        </span>
                      </button>

                      {isOpen && (
                        <div className="flex flex-col gap-2.5 border-t border-line bg-surface2 px-3 py-3">
                          <div className="mono break-all text-[11px] text-subtle">
                            {m.name} · {m.quant} · needs {m.required_gb} GB · {m.context} ctx
                          </div>

                          {(!m.gguf_sources || m.gguf_sources.length === 0) && (
                            <p className="flex items-start gap-1.5 text-[11px] leading-relaxed text-warn">
                              <HiOutlineExclamationTriangle className="mt-0.5 h-3.5 w-3.5 shrink-0" />
                              No GGUF build linked — Run needs a GGUF repo (the repo name usually
                              ends in -GGUF). Download below fetches the repo files as-is.
                            </p>
                          )}

                          <div className="flex flex-wrap items-center gap-2">
                            <Input
                              value={include}
                              onChange={(e) => setInclude(e.target.value)}
                              placeholder="File filter, e.g. *Q4_K_M*"
                              title="Only download matching files (useful for GGUF single-file pulls)"
                              aria-label="Download file filter"
                              className="mono h-7 min-w-[160px] flex-1 text-[11.5px]"
                            />
                            <Button
                              variant="primary"
                              size="sm"
                              icon={HiOutlineArrowDownTray}
                              onClick={() => startDownload(m.name)}
                            >
                              Download
                            </Button>
                            <Button
                              variant="secondary"
                              size="sm"
                              icon={HiOutlinePlay}
                              onClick={() => startServe(m.name)}
                              title="Register the downloaded GGUF with host Ollama (GPU) so Chat and Builds can use it"
                            >
                              Run
                            </Button>
                            <a
                              href={`https://huggingface.co/${m.name}`}
                              target="_blank"
                              rel="noreferrer"
                              className="inline-flex h-7 items-center gap-1.5 rounded-[7px] border border-line bg-surface2 px-2.5 text-[11.5px] font-medium text-muted transition-colors hover:border-line-strong hover:bg-surface3 hover:text-ink"
                            >
                              HF
                              <HiOutlineArrowTopRightOnSquare className="h-3 w-3" aria-hidden="true" />
                            </a>
                          </div>
                        </div>
                      )}
                    </div>
                  );
                })
              )}
            </div>

            <p className="text-[11px] leading-relaxed text-subtle">
              Fit engine adapted from Odysseus Cookbook / llmfit (MIT). Downloads go to the
              server's HuggingFace cache. Run registers GGUFs with host Ollama on your GPU.
            </p>
          </>
        )}
      </div>

      {configuring && cfgForm && (
        <ConfigureModal
          name={configuring}
          schema={schema}
          cfgForm={cfgForm}
          setCfgForm={setCfgForm}
          cfgCmd={cfgCmd}
          onClose={closeConfigure}
          onSave={saveConfigure}
          onPreview={previewCommand}
        />
      )}
    </div>
  );
}
