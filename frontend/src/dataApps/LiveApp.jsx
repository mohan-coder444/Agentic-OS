import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { HiOutlineArrowPath, HiOutlinePlus, HiOutlineTrash } from "react-icons/hi2";
import api from "../axios";
import { Button, IconButton, Input, Select, Skeleton, cx } from "../ui/primitives";
import {
  describeProjectError,
  filterRecords,
  formatValue,
  runMutation,
  toRecordValues,
  upsertRecord,
} from "./model";

const BASE = "/agent/projects";

/**
 * The trusted runtime for a saved project: a fixed React form, record list and
 * filter driven only by the validated definition. Nothing the model produced
 * is executed here; every value is rendered as text.
 */
export default function LiveApp({ project }) {
  const definition = project.definition;
  const fields = definition.fields;
  const [records, setRecords] = useState([]);
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState("");
  const [input, setInput] = useState({});
  const [fieldErrors, setFieldErrors] = useState({});
  const [saveError, setSaveError] = useState("");
  const [adding, setAdding] = useState(false);
  const [removing, setRemoving] = useState("");
  const [filterId, setFilterId] = useState(definition.filterField || fields[0]?.id || "");
  const [query, setQuery] = useState("");
  const [reload, setReload] = useState(0);
  // `seqRef` guards list loads only; mutations check `mountedRef` so a reload
  // during an add or delete can never leave its busy flag set.
  const seqRef = useRef(0);
  const mountedRef = useRef(true);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  useEffect(() => {
    setFilterId((current) =>
      fields.some((field) => field.id === current) ? current : definition.filterField || fields[0]?.id || ""
    );
  }, [definition, fields]);

  useEffect(() => {
    const seq = ++seqRef.current;
    const controller = new AbortController();
    setLoading(true);
    setLoadError("");
    api
      .get(`${BASE}/${encodeURIComponent(project.id)}/records`, { signal: controller.signal })
      .then((res) => {
        if (seq !== seqRef.current) return;
        setRecords(Array.isArray(res.data?.records) ? res.data.records : []);
      })
      .catch((error) => {
        const info = describeProjectError(error);
        if (seq === seqRef.current && !info.cancelled) setLoadError(info.message);
      })
      .finally(() => {
        if (seq === seqRef.current) setLoading(false);
      });
    return () => {
      controller.abort();
      seqRef.current += 1;
    };
  }, [project.id, reload]);

  const addRecord = useCallback(
    async (event) => {
      event.preventDefault();
      if (adding) return;
      const { values, errors } = toRecordValues(fields, input);
      setFieldErrors(errors);
      setSaveError("");
      if (Object.keys(errors).length) return;
      if (Object.keys(values).length === 0) {
        setSaveError("Fill in at least one field.");
        return;
      }
      setAdding(true);
      await runMutation({
        request: () =>
          api.post(`${BASE}/${encodeURIComponent(project.id)}/records`, {
            revision: project.revision,
            values,
          }),
        alive: () => mountedRef.current,
        onSuccess: (res) => {
          setRecords((list) => upsertRecord(list, res.data?.record));
          setInput({});
        },
        onError: (error) => setSaveError(describeProjectError(error).message),
        onSettled: () => setAdding(false),
      });
    },
    [adding, fields, input, project.id, project.revision]
  );

  const removeRecord = useCallback(
    async (recordId) => {
      if (removing) return;
      setRemoving(recordId);
      setSaveError("");
      await runMutation({
        request: () =>
          api.delete(`${BASE}/${encodeURIComponent(project.id)}/records/${encodeURIComponent(recordId)}`),
        alive: () => mountedRef.current,
        onSuccess: () => setRecords((list) => list.filter((record) => record.id !== recordId)),
        onError: (error) => setSaveError(describeProjectError(error).message),
        onSettled: () => setRemoving(""),
      });
    },
    [project.id, removing]
  );

  const filterField = fields.find((field) => field.id === filterId) || null;
  const visible = useMemo(() => filterRecords(records, filterField, query), [records, filterField, query]);

  return (
    <div className="flex min-h-0 flex-col gap-3" data-testid="data-app-live">
      <form
        onSubmit={addRecord}
        noValidate
        aria-label={`Add a ${definition.title} record`}
        className="rounded-lg border border-line bg-surface p-3"
      >
        <div className="grid gap-2 sm:grid-cols-2">
          {fields.map((field) => {
            const inputId = `live-${project.id}-${field.id}`;
            const errorId = `${inputId}-error`;
            const value = input[field.id] ?? "";
            const onChange = (event) => setInput((prev) => ({ ...prev, [field.id]: event.target.value }));
            return (
              <div key={field.id} className="flex min-w-0 flex-col gap-1">
                <label htmlFor={inputId} className="text-[11.5px] font-medium text-muted">
                  {field.label}
                </label>
                {field.type === "choice" ? (
                  <Select
                    id={inputId}
                    value={value}
                    onChange={onChange}
                    aria-invalid={!!fieldErrors[field.id]}
                    aria-describedby={fieldErrors[field.id] ? errorId : undefined}
                  >
                    <option value="">—</option>
                    {(field.options || []).map((option) => (
                      <option key={option} value={option}>
                        {option}
                      </option>
                    ))}
                  </Select>
                ) : (
                  <Input
                    id={inputId}
                    value={value}
                    onChange={onChange}
                    inputMode={field.type === "number" ? "decimal" : undefined}
                    maxLength={2000}
                    aria-invalid={!!fieldErrors[field.id]}
                    aria-describedby={fieldErrors[field.id] ? errorId : undefined}
                  />
                )}
                {fieldErrors[field.id] && (
                  <span id={errorId} className="text-[11px] text-danger">
                    {fieldErrors[field.id]}
                  </span>
                )}
              </div>
            );
          })}
        </div>
        <div className="mt-3 flex flex-wrap items-center gap-2">
          <Button type="submit" variant="primary" size="sm" icon={HiOutlinePlus} disabled={adding}>
            {adding ? "Adding…" : "Add record"}
          </Button>
          {saveError && (
            <span role="alert" className="min-w-0 flex-1 text-[11.5px] text-danger">
              {saveError}
            </span>
          )}
        </div>
      </form>

      <div className="flex min-h-0 flex-col rounded-lg border border-line bg-surface">
        <div className="flex flex-wrap items-center gap-2 border-b border-line px-3 py-2">
          <label className="sr-only" htmlFor={`filter-field-${project.id}`}>
            Filter by field
          </label>
          <Select
            id={`filter-field-${project.id}`}
            className="w-36"
            value={filterId}
            onChange={(event) => {
              setFilterId(event.target.value);
              setQuery("");
            }}
          >
            {fields.map((field) => (
              <option key={field.id} value={field.id}>
                {field.label}
              </option>
            ))}
          </Select>
          {filterField?.type === "choice" ? (
            <Select
              aria-label={`Filter value for ${filterField.label}`}
              className="min-w-0 flex-1"
              value={query}
              onChange={(event) => setQuery(event.target.value)}
            >
              <option value="">All</option>
              {(filterField.options || []).map((option) => (
                <option key={option} value={option}>
                  {option}
                </option>
              ))}
            </Select>
          ) : (
            <Input
              aria-label={`Filter value for ${filterField?.label || "field"}`}
              className="min-w-0 flex-1"
              placeholder={filterField?.type === "number" ? "Exact number" : "Contains…"}
              value={query}
              onChange={(event) => setQuery(event.target.value)}
            />
          )}
          <span className="text-[10.5px] text-subtle" aria-live="polite">
            {visible.length} of {records.length}
          </span>
          <IconButton label="Reload records" size="sm" onClick={() => setReload((n) => n + 1)} disabled={loading}>
            <HiOutlineArrowPath className={cx("h-3.5 w-3.5", loading && "motion-safe:animate-spin")} />
          </IconButton>
        </div>

        {loading && records.length === 0 ? (
          <div className="space-y-2 p-3">
            <Skeleton className="h-4 w-2/3" />
            <Skeleton className="h-4 w-1/2" />
          </div>
        ) : loadError ? (
          <p role="alert" className="p-3 text-[12px] text-danger">
            {loadError}
          </p>
        ) : visible.length === 0 ? (
          <p className="p-3 text-[12px] text-subtle">
            {records.length === 0 ? "No records yet. Add one above." : "No records match this filter."}
          </p>
        ) : (
          <div className="scroll-none min-h-0 overflow-auto">
            <table className="w-full border-collapse text-left text-[12px]">
              <thead className="sticky top-0 bg-surface2 text-[10.5px] uppercase tracking-[0.06em] text-subtle">
                <tr>
                  {fields.map((field) => (
                    <th key={field.id} scope="col" className="px-3 py-1.5 font-medium">
                      {field.label}
                    </th>
                  ))}
                  <th scope="col" className="w-10 px-2 py-1.5">
                    <span className="sr-only">Actions</span>
                  </th>
                </tr>
              </thead>
              <tbody>
                {visible.map((record) => (
                  <tr key={record.id} className="border-t border-line">
                    {fields.map((field) => (
                      <td
                        key={field.id}
                        className={cx("max-w-[16rem] truncate px-3 py-1.5 text-ink", field.type === "number" && "mono")}
                      >
                        {formatValue(record.values?.[field.id])}
                      </td>
                    ))}
                    <td className="px-2 py-1">
                      <IconButton
                        label="Delete record"
                        size="xs"
                        tone="danger"
                        disabled={!!removing}
                        onClick={() => removeRecord(record.id)}
                      >
                        <HiOutlineTrash className="h-3 w-3" />
                      </IconButton>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </div>
    </div>
  );
}
