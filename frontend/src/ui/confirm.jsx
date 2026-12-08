import { createContext, useCallback, useContext, useEffect, useRef, useState } from "react";
import { HiOutlineExclamationTriangle } from "react-icons/hi2";
import Modal from "./Modal";
import { Button } from "./primitives";

const ConfirmContext = createContext(null);

export function ConfirmProvider({ children }) {
  const [request, setRequest] = useState(null);
  const resolver = useRef(null);

  const confirm = useCallback((options) => {
    return new Promise((resolve) => {
      resolver.current = resolve;
      setRequest(typeof options === "string" ? { title: options } : options);
    });
  }, []);

  const settle = useCallback((value) => {
    const resolve = resolver.current;
    resolver.current = null;
    setRequest(null);
    resolve?.(value);
  }, []);

  useEffect(() => {
    if (!request) return undefined;
    const onKey = (event) => {
      if (event.key === "Enter") {
        event.preventDefault();
        settle(true);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [request, settle]);

  return (
    <ConfirmContext.Provider value={confirm}>
      {children}
      <Modal
        open={!!request}
        onClose={() => settle(false)}
        title={request?.title || "Are you sure?"}
        description={request?.description}
        icon={HiOutlineExclamationTriangle}
        iconTone={request?.tone === "danger" ? "danger" : "brass"}
        size="sm"
        footer={
          <>
            <Button variant="ghost" onClick={() => settle(false)}>
              {request?.cancelLabel || "Cancel"}
            </Button>
            <Button
              variant={request?.tone === "danger" ? "danger" : "primary"}
              onClick={() => settle(true)}
              autoFocus
            >
              {request?.confirmLabel || "Confirm"}
            </Button>
          </>
        }
      >
        <p className="text-[13px] leading-relaxed text-muted">
          {request?.body || "This action can't be undone."}
        </p>
      </Modal>
    </ConfirmContext.Provider>
  );
}

export function useConfirm() {
  const ctx = useContext(ConfirmContext);
  if (!ctx) throw new Error("useConfirm must be used inside <ConfirmProvider>");
  return ctx;
}
