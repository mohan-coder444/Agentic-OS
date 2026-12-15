import { useEffect, useRef, useState } from "react";
import { useSelector } from "react-redux";
import { useWorkspaceDispatch } from "../store";
import {
  HiOutlineArrowDownTray,
  HiOutlineArrowRightStartOnRectangle,
  HiOutlineArrowUp,
  HiOutlineArrowsRightLeft,
  HiOutlineChatBubbleLeftRight,
  HiOutlineChevronDown,
  HiOutlineCodeBracket,
  HiOutlineCodeBracketSquare,
  HiOutlineCpuChip,
  HiOutlineDocumentText,
  HiOutlineEllipsisHorizontal,
  HiOutlineGlobeAlt,
  HiOutlinePaperClip,
  HiOutlinePhoto,
  HiOutlinePlus,
  HiOutlinePresentationChartBar,
  HiOutlineTrash,
  HiOutlineXMark,
} from "react-icons/hi2";
import ReactMarkdown from "react-markdown";
import remarkGfm from "remark-gfm";
import { setBuilds, removeBuild, setActiveBuildId } from "../slices/builderSlice";
import {
  destroyedSelectionFor,
  isEphemeralBuildId,
  planRefreshRestore,
  readBuildFocus,
  readSelectedBuildId,
  writeBuildFocus,
  writeSelectedBuildId,
} from "../websiteBuild";
import CodePreview from "./CodePreview";
import ArtifactPanel from "./ArtifactPanel";
import LoadingAnimation from "./LoadingAnimation";
import BuildView from "./BuildView";
import { ContextBar, useWorkspace } from "../workspace";
import api from "../axios";
import { describeAgentError } from "../agentError";
import { Avatar, Mark } from "../brand";
import { Button, Dot, IconButton, Pill, Segmented, cx } from "../ui/primitives";
import { useToast } from "../ui/toast";
import { useConfirm } from "../ui/confirm";
import {
  setConversations,
  setActiveId,
  setMessages,
  addConversation,
  addMessages,
  updateConversationTitle,
  removeConversation,
  setView,
  setError,
  clearError,
} from "../slices/chatSlice";

const AGENTS = [
  { id: "auto", label: "Auto", icon: HiOutlineArrowsRightLeft },
  { id: "chat", label: "Chat", icon: HiOutlineChatBubbleLeftRight },
  { id: "local", label: "Local", icon: HiOutlineCpuChip },
  { id: "search", label: "Search", icon: HiOutlineGlobeAlt },
  { id: "coding", label: "Coding", icon: HiOutlineCodeBracket },
  { id: "pdf", label: "PDF", icon: HiOutlineDocumentText },
  { id: "ppt", label: "PPT", icon: HiOutlinePresentationChartBar },
  { id: "image", label: "Image", icon: HiOutlinePhoto },
];

const SUGGESTIONS = [
  { label: "Build", text: "Write a Netflix clone landing page" },
  { label: "Explain", text: "Explain Redis persistence like I'm new to it" },
  { label: "Draft", text: "Draft a project review deck outline" },
];

function timeOf(iso) {
  if (!iso) return "";
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return "";
  return d.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
}

function shortModel(name) {
  return (name || "").replace(/^local:/, "");
}

function browserStorage(kind) {
  try {
    if (typeof window === "undefined") return null;
    return kind === "session" ? window.sessionStorage : window.localStorage;
  } catch {
    return null;
  }
}

function browserOrigin() {
  try {
    return typeof window === "undefined" ? "" : window.location.origin;
  } catch {
    return "";
  }
}

// Agents throw instead of returning an empty answer, so a 200 without text is
// a contract violation. Surface it as a failure rather than printing a stand-in
// into an assistant bubble (spec §3.5 removed the "No response" fallback).
function requireReply(data) {
  const reply = data?.aiResponse;
  if (typeof reply === "string" && reply.trim()) return reply;
  const err = new Error("The service answered without a reply.");
  err.response = {
    status: 502,
    data: {
      message: "The service answered without a reply.",
      code: "MODEL_UNAVAILABLE",
      retryable: true,
    },
  };
  throw err;
}

export default function Chat({ sidebarOpen, onSidebarOpenChange, onLogout }) {
  const { workspaceContext } = useWorkspace();
  const dispatch = useWorkspaceDispatch();
  const toast = useToast();
  const confirm = useConfirm();
  const { conversations, activeId, messages, view, errors } = useSelector((s) => s.chat);
  const { builds, buildsById, activeBuildId } = useSelector((s) => s.builder);
  const user = useSelector((s) => s.user.userData);
  const ownerId = user?._id || null;

  const [input, setInput] = useState("");
  const [sending, setSending] = useState(false);
  const [attachedFile, setAttachedFile] = useState(null);
  const [previewUrl, setPreviewUrl] = useState(null);
  const [selectedAgent, setSelectedAgent] = useState("auto");
  const [localModels, setLocalModels] = useState([]);
  const [selectedLocalModel, setSelectedLocalModel] = useState("auto");
  // Gemini/Mistral models the server has keys for; "default" keeps the Groq chat model.
  const [chatModels, setChatModels] = useState([]);
  const [selectedChatModel, setSelectedChatModel] = useState("default");
  const [modelMenuOpen, setModelMenuOpen] = useState(false);
  const [conversationsError, setConversationsError] = useState(false);

  const fileInputRef = useRef(null);
  const textareaRef = useRef(null);
  const threadRef = useRef(null);
  const modelMenuRef = useRef(null);
  // Until the builds list has loaded and the refresh-restore plan has run,
  // the persistence effects below must not overwrite the remembered
  // selection/focus they are about to read. State (not a ref) so the
  // effects re-run once it settles even if nothing else changed.
  const [restoreSettled, setRestoreSettled] = useState(false);

  const activeMessages = messages[activeId] || [];
  const activeConversation = conversations.find((c) => c._id === activeId);
  const activeError = errors[activeId];

  // Rendered in both the empty and the populated branch below. A request
  // refused before the agent ran leaves no stored message, so reselecting the
  // thread empties the transcript while the error is still what the user needs
  // to see; inside the populated branch alone it would vanish.
  function errorPanel() {
    if (!activeError) return null;
    return (
      <div className="mx-auto flex max-w-thread gap-3">
        <Mark size={27} />
        <div className="min-w-0 flex-1 rounded-xl border border-[color:var(--danger-line)] bg-[color:var(--danger-soft)] px-4 py-3">
          <p className="text-[13px] leading-relaxed text-ink">{activeError.text}</p>
          {activeError.retryable && (
            <button
              type="button"
              onClick={handleRetry}
              disabled={sending}
              className="mt-2 text-[12px] font-medium text-danger underline underline-offset-2 disabled:opacity-50"
            >
              Retry
            </button>
          )}
        </div>
      </div>
    );
  }

  // Object URL for the image thumbnail — revoked on change/unmount so blobs don't leak.
  const attachedRaw = attachedFile?.file;
  useEffect(() => {
    if (!attachedRaw || !attachedRaw.type?.startsWith("image/")) {
      setPreviewUrl(null);
      return undefined;
    }
    const url = URL.createObjectURL(attachedRaw);
    setPreviewUrl(url);
    return () => URL.revokeObjectURL(url);
  }, [attachedRaw]);

  // Load local (Cookbook-served) models for the Local pill's model switcher.
  useEffect(() => {
    if (selectedAgent !== "local" && localModels.length > 0) return;
    api
      .get("/cookbook/serve/models")
      .then((r) => setLocalModels(r.data.models || []))
      .catch(() => {});
  }, [selectedAgent]); // eslint-disable-line react-hooks/exhaustive-deps

  // Hosted chat models (Gemini, Mistral) the server has keys for.
  useEffect(() => {
    api
      .get("/agent/models/chat")
      .then((r) => setChatModels(Array.isArray(r.data.chatModels) ? r.data.chatModels : []))
      .catch(() => {});
  }, []);

  // A choice the server no longer offers falls back to the default chat model.
  useEffect(() => {
    if (selectedChatModel !== "default" && !chatModels.some((m) => m.id === selectedChatModel)) {
      setSelectedChatModel("default");
    }
  }, [chatModels, selectedChatModel]);

  // Each pill has its own menu, so switching pills closes the open one.
  useEffect(() => setModelMenuOpen(false), [selectedAgent]);

  // Load conversations on mount.
  const loadConversations = () => {
    api
      .get("/chat/conversations")
      .then((r) => {
        setConversationsError(false);
        dispatch(setConversations(r.data.conversations));
      })
      .catch(() => setConversationsError(true));
  };

  useEffect(() => {
    loadConversations();
  }, [dispatch]); // eslint-disable-line react-hooks/exhaustive-deps

  // Load build sessions on mount — same pattern as conversations. Once the
  // list lands, restore this account's last selected website from storage
  // (id only); the Build view itself reopens only when this tab was on it.
  useEffect(() => {
    setRestoreSettled(false);
    const ownerAtLoad = ownerId;
    const origin = browserOrigin();
    api
      .get("/chat/builds")
      .then((r) => {
        const builds = r.data.builds || [];
        dispatch(setBuilds(builds));
        if (ownerAtLoad) {
          const storedId = readSelectedBuildId(browserStorage("local"), ownerAtLoad, origin);
          const plan = planRefreshRestore({
            builds,
            storedId,
            hadBuildFocus: readBuildFocus(browserStorage("session"), ownerAtLoad, origin),
          });
          if (plan.buildId) dispatch(setActiveBuildId(plan.buildId));
          else if (storedId) writeSelectedBuildId(browserStorage("local"), ownerAtLoad, null, origin);
          if (plan.view) dispatch(setView(plan.view));
        }
        setRestoreSettled(true);
      })
      .catch((e) => {
        setRestoreSettled(true);
        console.warn("builds failed to load:", e?.response?.status || e?.message);
      });
  }, [dispatch, ownerId]);

  // Persist only the selected website's id, per account and origin. Clearing
  // follows the selection (New build, deletion, an unsaved draft), so a
  // deleted or abandoned site is never reopened on the next refresh.
  useEffect(() => {
    if (!restoreSettled || !ownerId) return;
    writeSelectedBuildId(browserStorage("local"), ownerId, activeBuildId, browserOrigin());
  }, [activeBuildId, ownerId, restoreSettled]);

  // Tab-specific focus: remember that this tab was on Build so a refresh
  // reopens it there instead of hijacking a tab that was in Chats.
  useEffect(() => {
    if (!restoreSettled || !ownerId) return;
    writeBuildFocus(browserStorage("session"), ownerId, view === "build", browserOrigin());
  }, [view, ownerId, restoreSettled]);

  // Load messages when active changes.
  useEffect(() => {
    if (!activeId || messages[activeId]) return;
    api
      .get(`/chat/conversations/${activeId}/messages`)
      .then((r) => dispatch(setMessages({ conversationId: activeId, messages: r.data.messages })))
      .catch((e) => console.warn("messages failed to load:", e?.response?.status || e?.message));
  }, [activeId, messages, dispatch]);

  // Auto-grow the composer up to a ceiling; scroll the thread to the latest turn.
  useEffect(() => {
    const el = textareaRef.current;
    if (!el) return;
    el.style.height = "auto";
    el.style.height = `${Math.min(el.scrollHeight, 140)}px`;
  }, [input, attachedFile]);

  useEffect(() => {
    const el = threadRef.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, [activeId, activeMessages.length, sending]);

  // Close the model popover on outside click.
  useEffect(() => {
    if (!modelMenuOpen) return undefined;
    const onDown = (event) => {
      if (modelMenuRef.current && !modelMenuRef.current.contains(event.target)) setModelMenuOpen(false);
    };
    document.addEventListener("mousedown", onDown);
    return () => document.removeEventListener("mousedown", onDown);
  }, [modelMenuOpen]);

  const clearAttachedFile = () => {
    setAttachedFile(null);
    if (fileInputRef.current) fileInputRef.current.value = "";
  };

  const handleNewChat = async () => {
    try {
      const res = await api.post("/chat/conversations", { title: "New chat" });
      dispatch(addConversation(res.data.conversation));
      onSidebarOpenChange?.(false);
    } catch (e) {
      console.error("new chat failed:", e.response?.data || e.message);
      toast.error(
        "Could not start a chat",
        e.response?.data?.message || e.message || "Check that the chat service is reachable."
      );
    }
  };

  // Clicking a website always lands in Build — including from Chats, where
  // the sidebar lists builds below the conversations.
  const activateBuild = (build) => {
    dispatch(setActiveBuildId(build._id));
    dispatch(setView("build"));
    onSidebarOpenChange?.(false);
  };

  // New build always starts a separate website. An unsaved generated draft
  // is never discarded silently: its removal is asked for out loud, because
  // refresh or account switching would lose it without asking.
  const handleNewBuild = async () => {
    const active = activeBuildId ? buildsById[activeBuildId] : null;
    if (active?._ephemeral || isEphemeralBuildId(activeBuildId)) {
      const label = active?.title || "this unsaved site";
      const ok = await confirm({
        title: "Discard unsaved site?",
        body: `“${label}” was generated but never saved. Starting a new build discards this unsaved copy permanently — download it first if you need it.`,
        confirmLabel: "Discard unsaved site",
        tone: "danger",
      });
      if (!ok) return;
      dispatch(removeBuild(activeBuildId));
    } else {
      // Dispatching even when already null bumps the selection epoch, which
      // invalidates any in-flight generation started from the blank state.
      dispatch(setActiveBuildId(null));
    }
    onSidebarOpenChange?.(false);
  };

  // Optimistic delete: drop from Redux first so the row disappears instantly,
  // then restore by refetching if the server rejects it.
  const handleDeleteConversation = async (event, conversation) => {
    event.stopPropagation();
    event.preventDefault();
    const label = conversation.title || "this chat";
    const ok = await confirm({
      title: "Delete conversation?",
      body: `“${label}” and its messages will be removed permanently.`,
      confirmLabel: "Delete",
      tone: "danger",
    });
    if (!ok) return;

    dispatch(removeConversation(conversation._id));
    try {
      await api.delete(`/chat/conversations/${conversation._id}`);
      toast.success("Conversation deleted");
    } catch (err) {
      console.error("delete conversation failed:", err.response?.data || err.message);
      toast.error("Delete failed", err.response?.data?.message || err.message);
      try {
        const r = await api.get("/chat/conversations");
        dispatch(setConversations(r.data.conversations));
      } catch {
        /* sidebar re-hydrates on next page load */
      }
    }
  };

  const handleDeleteBuild = async (event, build) => {
    event.stopPropagation();
    event.preventDefault();
    const label = build.title || "this website";
    const ephemeral = Boolean(build._ephemeral || buildsById[build._id]?._ephemeral || isEphemeralBuildId(build._id));
    const ok = await confirm(
      ephemeral
        ? {
            title: "Discard unsaved site?",
            body: `“${label}” was generated but never saved to your account. Discarding it removes this unsaved copy permanently.`,
            confirmLabel: "Discard unsaved site",
            tone: "danger",
          }
        : {
            title: "Delete website?",
            body: `“${label}” and every version of this website will be removed permanently.`,
            confirmLabel: "Delete website",
            tone: "danger",
          }
    );
    if (!ok) return;

    dispatch(removeBuild(build._id));
    if (ephemeral) {
      // Never saved server-side, so there is nothing to DELETE — local
      // removal is the whole operation.
      toast.info("Unsaved site discarded", "It was never saved to your account.");
      return;
    }
    try {
      await api.delete(`/chat/builds/${build._id}`);
      toast.success("Website deleted");
      const destroyed = destroyedSelectionFor(build._id);
      const origin = browserOrigin();
      if (
        ownerId &&
        destroyed &&
        readSelectedBuildId(browserStorage("local"), ownerId, origin) === destroyed
      ) {
        writeSelectedBuildId(browserStorage("local"), ownerId, null, origin);
      }
    } catch (err) {
      console.error("delete build failed:", err.response?.data || err.message);
      toast.error("Delete failed", err.response?.data?.message || err.message);
      try {
        const r = await api.get("/chat/builds");
        dispatch(setBuilds(r.data.builds || []));
      } catch {
        /* ignored */
      }
    }
  };

  const handleSend = async () => {
    if (!input.trim() || !activeId) return;
    const content = input.trim();
    // If a file was uploaded, route to the matching analyzer agent.
    const upload = attachedFile?.fileName ? attachedFile : null;
    const agent = upload ? (upload.fileType === "pdf" ? "pdf-rag" : "image-analyzer") : selectedAgent.toLowerCase();
    setInput("");
    clearAttachedFile();
    setSending(true);
    const body = {
      prompt: content,
      workspaceContext,
      conversationId: activeId,
      agent,
      ...(upload ? { fileName: upload.fileName, fileType: upload.fileType } : {}),
    };
    if (agent === "local" && selectedLocalModel !== "auto") body.model = selectedLocalModel;
    if (agent === "chat" && selectedChatModel !== "default") body.model = selectedChatModel;
    try {
      const agentRes = await api.post("/agent/run", body);
      const realContent = requireReply(agentRes.data);
      const artifacts = agentRes.data.artifacts || [];
      const userMsg = { _id: `u-${Date.now()}`, role: "user", content, createdAt: new Date().toISOString() };
      const assistantMsg = {
        _id: `a-${Date.now() + 1}`,
        role: "assistant",
        content: realContent,
        routing: agentRes.data.routing,
        route: agentRes.data.route,
        artifacts,
        createdAt: new Date().toISOString(),
      };
      dispatch(addMessages({ conversationId: activeId, userMsg, assistantMsg }));
      // This turn succeeded, so an earlier failure for this thread is stale.
      dispatch(clearError(activeId));
      const activeConv = conversations.find((c) => c._id === activeId);
      if (activeConv?.title === "New chat") {
        dispatch(updateConversationTitle({ id: activeId, title: content.slice(0, 50) }));
      }
    } catch (e) {
      console.error("agent error:", e.response?.status || e.code);
      // Keep the user's message on screen. The agent stores it before it runs,
      // so for a model failure it already exists in the transcript; for a
      // request refused before that (400/403/413/429) it was never stored, so
      // the bubble is local only. The reply is never shown as an assistant
      // answer. `status` is kept because a rate-limited retry must store the
      // prompt the first refusal skipped.
      const info = describeAgentError(e);
      dispatch(addMessages({
        conversationId: activeId,
        userMsg: { _id: `u-${Date.now()}`, role: "user", content, createdAt: new Date().toISOString() },
      }));
      dispatch(setError({
        conversationId: activeId,
        error: {
          text: info.text,
          retryable: info.retryable,
          code: info.code,
          status: info.status,
          stored: info.stored,
          prompt: content,
          agent,
          model: body.model,
          workspaceContext: body.workspaceContext,
          fileName: body.fileName,
          fileType: body.fileType,
        },
      }));
      toast.error("Request failed", info.text);
    } finally {
      setSending(false);
    }
  };

  const handleRetry = async () => {
    const error = errors[activeId];
    if (!error) return;
    setSending(true);
    try {
      // `/agent/run` stores the prompt unless `retry: true`. Skip the write
      // if any earlier attempt already stored it.
      const res = await api.post("/agent/run", {
        prompt: error.prompt,
        workspaceContext: error.workspaceContext,
        conversationId: activeId,
        agent: error.agent,
        ...(error.model ? { model: error.model } : {}),
        ...(error.fileName ? { fileName: error.fileName, fileType: error.fileType } : {}),
        ...(error.stored ? { retry: true } : {}),
      });
      const assistantMsg = {
        _id: `a-${Date.now()}`,
        role: "assistant",
        content: requireReply(res.data),
        routing: res.data.routing,
        route: res.data.route,
        artifacts: res.data.artifacts || [],
        createdAt: new Date().toISOString(),
      };
      dispatch(addMessages({ conversationId: activeId, assistantMsg }));
      dispatch(clearError(activeId));
      const messages = await api.get(`/chat/conversations/${activeId}/messages`).catch(() => null);
      if (messages?.data?.messages) {
        const restored = messages.data.messages;
        if (restored.at(-1)?.role === "assistant" && restored.at(-1).content === assistantMsg.content) {
          Object.assign(restored.at(-1), { routing: assistantMsg.routing, route: assistantMsg.route });
        }
        dispatch(setMessages({ conversationId: activeId, messages: restored }));
      }
    } catch (e) {
      const info = describeAgentError(e);
      dispatch(setError({
        conversationId: activeId,
        error: { ...error, text: info.text, retryable: info.retryable, code: info.code, status: info.status, stored: error.stored || info.stored },
      }));
      toast.error("Retry failed", info.text);
    } finally {
      setSending(false);
    }
  };

  const handleUpload = async (event) => {
    const file = event.target.files?.[0];
    if (!file) return;
    const meta = { name: file.name, file, size: file.size, type: file.type };
    setAttachedFile({ ...meta, uploading: true });
    try {
      const form = new FormData();
      form.append("file", file);
      const res = await api.post("/agent/upload", form);
      const { fileName, fileType } = res.data;
      setAttachedFile({ ...meta, fileName, fileType });
      // Chip shows the file, so only seed a prompt when the box is empty.
      setInput((prev) => prev || (fileType === "pdf" ? "Summarize this PDF" : "Describe this image"));
    } catch (err) {
      console.error("upload failed:", err.response?.data || err.message);
      toast.error("Upload failed", err.response?.data?.message || err.message);
      clearAttachedFile();
    }
  };

  const handleDownloadPdf = async (message) => {
    const s3Match =
      message.content.match(/https:\/\/[^\s]+\.pdf[^\s]*/i) || message.content.match(/https:\/\/mock-s3[^\s]*/i);
    const s3Url = s3Match ? s3Match[0] : null;

    if (s3Url && s3Url.includes("s3.amazonaws.com")) {
      window.open(s3Url, "_blank");
      try {
        const res = await fetch(s3Url);
        const blob = await res.blob();
        const url = URL.createObjectURL(blob);
        const a = document.createElement("a");
        a.href = url;
        a.download = s3Url.split("/").pop().split("?")[0];
        document.body.appendChild(a);
        a.click();
        a.remove();
        setTimeout(() => URL.revokeObjectURL(url), 1000);
        return;
      } catch {
        /* fall through to local generation */
      }
    }

    try {
      const { PDFDocument, StandardFonts, rgb } = await import("pdf-lib");
      const pdfDoc = await PDFDocument.create();
      let page = pdfDoc.addPage([595, 842]);
      const font = await pdfDoc.embedFont(StandardFonts.Helvetica);
      const fontBold = await pdfDoc.embedFont(StandardFonts.HelveticaBold);
      const sanitized = message.content.replace(/[^\x00-\x7F]/g, "");
      const lines = sanitized.split("\n");
      let y = 750;
      page.drawText("Nexus AI — PDF", { x: 50, y, size: 14, font: fontBold, color: rgb(0.2, 0.2, 0.8) });
      y -= 20;
      page.drawText("Generated by Nexus AI", { x: 50, y, size: 8, font, color: rgb(0.5, 0.5, 0.5) });
      y -= 20;
      for (const line of lines) {
        if (y < 30) {
          page = pdfDoc.addPage([595, 842]);
          y = 780;
        }
        try {
          page.drawText(line.slice(0, 90), { x: 50, y, size: 8, font, color: rgb(0, 0, 0) });
        } catch {
          /* skip unencodable glyph */
        }
        y -= 10;
      }
      const bytes = await pdfDoc.save();
      const blob = new Blob([bytes], { type: "application/pdf" });
      const url = URL.createObjectURL(blob);
      const a = document.createElement("a");
      a.href = url;
      a.download = "Nexus-AI.pdf";
      document.body.appendChild(a);
      a.click();
      a.remove();
      setTimeout(() => URL.revokeObjectURL(url), 1000);
    } catch (err) {
      console.error("PDF gen failed:", err);
      toast.error("PDF generation failed", err.message);
    }
  };

  const isChats = view === "chats";
  // Several untitled threads would all be announced as "New chat"; number them for screen readers.
  const untitledNames = new Map();
  conversations.forEach((c) => {
    if (!c.title || c.title === "New chat") untitledNames.set(c._id, `New chat ${untitledNames.size + 1}`);
  });
  const chatMenu = selectedAgent === "chat" && chatModels.length > 0;
  const localMenu = selectedAgent === "local" && localModels.length > 0;
  const modelLabel =
    selectedAgent === "local" && selectedLocalModel !== "auto"
      ? shortModel(selectedLocalModel)
      : selectedAgent === "chat" && selectedChatModel !== "default"
        ? chatModels.find((m) => m.id === selectedChatModel)?.label || selectedChatModel
        : selectedAgent === "chat"
          ? "default chat model"
          : "auto · best fit";
  const menuOptions = chatMenu
    ? [{ value: "default", label: "Default chat model" }, ...chatModels.map((m) => ({ value: m.id, label: m.label }))]
    : [{ value: "auto", label: "Auto · Cookbook default" }, ...localModels.map((m) => ({ value: `local:${m.name}`, label: m.label || m.name }))];
  const menuValue = chatMenu ? selectedChatModel : selectedLocalModel;
  const canSend = !!input.trim() && !sending;

  return (
    <div className="flex h-full min-h-0">
      {sidebarOpen && (
        <div
          onClick={() => onSidebarOpenChange?.(false)}
          aria-hidden="true"
          className="fixed inset-0 top-14 z-30 bg-black/55 backdrop-blur-[2px] lg:hidden"
        />
      )}

      {/* ── sidebar ── */}
      <aside
        aria-label="Workspace"
        className={cx(
          "fixed bottom-0 left-0 top-14 z-40 flex w-[288px] flex-col border-r border-line bg-elev transition-transform duration-200 ease-out lg:static lg:z-auto lg:translate-x-0",
          sidebarOpen ? "translate-x-0 shadow-float" : "-translate-x-full"
        )}
      >
        <div className="flex flex-col gap-2.5 px-3 pb-2.5 pt-3.5">
          {isChats ? (
            <button
              type="button"
              onClick={handleNewChat}
              className="flex h-[38px] items-center justify-center gap-2 rounded-[10px] bg-brass text-[13px] font-semibold text-brass-ink shadow-[0_1px_0_rgba(255,255,255,.18)_inset,0_8px_18px_-12px_var(--accent)] transition-colors hover:bg-brass-hover active:translate-y-px"
            >
              <HiOutlinePlus className="h-4 w-4" aria-hidden="true" />
              New chat
            </button>
          ) : (
            <button
              type="button"
              onClick={handleNewBuild}
              className="flex h-[38px] items-center justify-center gap-2 rounded-[10px] bg-brass text-[13px] font-semibold text-brass-ink shadow-[0_1px_0_rgba(255,255,255,.18)_inset,0_8px_18px_-12px_var(--accent)] transition-colors hover:bg-brass-hover active:translate-y-px"
            >
              <HiOutlinePlus className="h-4 w-4" aria-hidden="true" />
              New build
            </button>
          )}

          <div className="grid grid-cols-2 gap-0.5 rounded-[10px] border border-line bg-surface2 p-[3px]">
            {[
              { id: "chats", label: "Chats", icon: HiOutlineChatBubbleLeftRight },
              { id: "build", label: "Build", icon: HiOutlineCodeBracketSquare },
            ].map((item) => {
              const Icon = item.icon;
              const active = view === item.id;
              return (
                <button
                  key={item.id}
                  type="button"
                  aria-pressed={active}
                  onClick={() => {
                    dispatch(setView(item.id));
                    onSidebarOpenChange?.(false);
                  }}
                  className={cx(
                    "flex h-[27px] items-center justify-center gap-1.5 rounded-[7px] text-[12px] font-medium transition-colors",
                    active
                      ? "border border-line bg-surface text-ink shadow-[0_1px_2px_rgba(0,0,0,.18)]"
                      : "border border-transparent text-muted hover:text-ink"
                  )}
                >
                  <Icon className={cx("h-3.5 w-3.5", active && "text-brass")} aria-hidden="true" />
                  {item.label}
                </button>
              );
            })}
          </div>
        </div>

        <div className="scroll-none min-h-0 flex-1 overflow-y-auto px-2 pb-2.5">
          {isChats ? (
            <>
              <SideLabel text="Recent" count={conversations.length} />
              {conversations.length === 0 ? (
                conversationsError ? (
                  <>
                    <div role="alert" className="mx-1 mb-2 rounded-lg border border-[color:var(--danger-line)] bg-[color:var(--danger-soft)] px-2.5 py-2">
                      <p className="text-[12px] font-medium leading-snug text-ink">Couldn't load conversations.</p>
                      <p className="mt-0.5 text-[11.5px] leading-snug text-muted">
                        The chat service didn't answer. New messages still work.
                      </p>
                      <Button size="sm" variant="secondary" className="mt-2" onClick={loadConversations}>
                        Try again
                      </Button>
                    </div>
                  </>
                ) : (
                  <p className="px-2.5 pb-2 pt-1 text-[11.5px] leading-relaxed text-subtle">
                    No conversations yet. Start one above.
                  </p>
                )
              ) : (
                conversations.map((c) => (
                  <SideRow
                    key={c._id}
                    icon={HiOutlineChatBubbleLeftRight}
                    title={c.title || "New chat"}
                    accessibleTitle={untitledNames.get(c._id)}
                    active={activeId === c._id}
                    onActivate={() => {
                      dispatch(setActiveId(c._id));
                      onSidebarOpenChange?.(false);
                    }}
                    onDelete={(event) => handleDeleteConversation(event, c)}
                    deleteLabel={`Delete conversation: ${untitledNames.get(c._id) || c.title}`}
                  />
                ))
              )}

              {builds.length > 0 && (
                <>
                  <SideLabel text="Builds" count={builds.length} className="mt-1" />
                  {builds.map((b) => (
                    <SideRow
                      key={b._id}
                      icon={HiOutlineCodeBracketSquare}
                      title={b.title || "Untitled build"}
                      active={activeBuildId === b._id}
                      onActivate={() => activateBuild(b)}
                      onDelete={(event) => handleDeleteBuild(event, b)}
                      deleteLabel={`${b._ephemeral ? "Discard unsaved site" : "Delete website"}: ${b.title || "Untitled"}`}
                    />
                  ))}
                </>
              )}
            </>
          ) : (
            <>
              <SideLabel text="Recent builds" count={builds.length} />
              {builds.length === 0 ? (
                <p className="px-2.5 pb-2 pt-1 text-[11.5px] leading-relaxed text-subtle">
                  No saved builds. Describe a site and generate one below.
                </p>
              ) : (
                builds.map((b) => (
                  <SideRow
                    key={b._id}
                    icon={HiOutlineCodeBracketSquare}
                    title={b.title || "Untitled build"}
                    active={activeBuildId === b._id}
                    onActivate={() => activateBuild(b)}
                    onDelete={(event) => handleDeleteBuild(event, b)}
                    deleteLabel={`${b._ephemeral ? "Discard unsaved site" : "Delete website"}: ${b.title || "Untitled"}`}
                  />
                ))
              )}
            </>
          )}
        </div>

        <div className="border-t border-line p-2.5">
          <div className="flex items-center gap-2.5 rounded-[10px] p-1.5 transition-colors hover:bg-surface2">
            <Avatar user={user} size={30} />
            <div className="min-w-0 flex-1 leading-tight">
              <p className="truncate text-[12.5px] font-medium text-ink">{user?.name || user?.email || "Signed in"}</p>
              <p className="truncate text-[11px] text-subtle">{user?.email}</p>
            </div>
            <IconButton label="Log out" size="sm" tone="danger" onClick={onLogout}>
              <HiOutlineArrowRightStartOnRectangle className="h-4 w-4" />
            </IconButton>
          </div>
        </div>
      </aside>

      {/* ── main ── */}
      <main className="relative flex min-h-0 min-w-0 flex-1 flex-col">
        {view === "build" ? (
          <BuildView />
        ) : (
          <>
            <div className="relative z-[6] flex h-[53px] shrink-0 items-center border-b border-line bg-bg px-4">
              <div className="mx-auto flex w-full max-w-thread items-center gap-3">
                <h1 className="min-w-0 truncate text-[13.5px] font-medium tracking-[-0.005em] text-ink">
                  {activeConversation?.title || "New chat"}
                </h1>
                <span className="hidden items-center gap-1.5 rounded-md border border-line bg-surface px-2 py-[3px] text-[10.5px] text-muted sm:inline-flex">
                  <Dot tone={sending ? "warn" : "ok"} />
                  <span className="mono">{selectedAgent === "auto" ? "auto routing" : selectedAgent}</span>
                </span>
                {/* The dot only changes colour; say the same thing to screen readers. */}
                <span className="sr-only" role="status" aria-live="polite">
                  {sending ? "Nexus is answering" : ""}
                </span>
                <span className="hidden items-center rounded-md border border-line bg-surface px-2 py-[3px] text-[10.5px] text-muted md:inline-flex">
                  <span className="mono">20-turn memory</span>
                </span>
                <div className="flex-1" />
                {activeId && (
                  <IconButton
                    label="Delete this conversation"
                    size="sm"
                    tone="danger"
                    onClick={(event) => {
                      const conv = conversations.find((c) => c._id === activeId);
                      if (conv) handleDeleteConversation(event, conv);
                    }}
                  >
                    <HiOutlineEllipsisHorizontal className="h-4 w-4" />
                  </IconButton>
                )}
              </div>
            </div>

            <div
              ref={threadRef}
              className="scroll-none min-h-0 flex-1 overflow-y-auto overflow-x-hidden px-4 pb-4 pt-6 sm:px-6"
            >
              {!activeId ? (
                <div className="mx-auto flex h-full max-w-thread items-center justify-center">
                  <div className="flex max-w-sm flex-col items-center gap-3 text-center">
                    <Mark size={38} />
                    <h2 className="font-display text-[30px] leading-none text-ink">Nothing open yet</h2>
                    <p className="text-[13px] leading-relaxed text-muted">
                      <span className="hidden lg:inline">Pick a conversation in the sidebar, or start a fresh one.</span>
                      <span className="lg:hidden">Open your conversations from the menu, or start a fresh one.</span>
                    </p>
                    {/* The sidebar already has New chat on wide screens; keep one primary action there. */}
                    <Button variant="primary" icon={HiOutlinePlus} className="mt-1 lg:hidden" onClick={handleNewChat}>
                      New chat
                    </Button>
                  </div>
                </div>
              ) : activeMessages.length === 0 && !sending ? (
                <>
                  {errorPanel()}
                  <div className="mx-auto flex h-full max-w-thread flex-col items-center justify-center py-10 text-center">
                  <Mark size={40} />
                  <h2 className="mt-5 font-display text-[clamp(2rem,4vw,2.6rem)] leading-none tracking-[-0.015em] text-ink">
                    What should we think about?
                  </h2>
                  <p className="mt-3 max-w-sm text-[13px] leading-relaxed text-muted">
                    Ask for code, a summary, a deck, an image — or take one of these.
                  </p>
                  <div className="mt-7 grid w-full max-w-lg gap-2 sm:grid-cols-3">
                    {SUGGESTIONS.map((s) => (
                      <button
                        key={s.text}
                        type="button"
                        onClick={() => setInput(s.text)}
                        className="group rounded-xl border border-line bg-surface px-3 py-3 text-left transition-colors duration-150 hover:border-line-strong hover:bg-surface2"
                      >
                        <span className="micro text-[9.5px]">{s.label}</span>
                        <span className="mt-1 block text-[12px] leading-snug text-muted group-hover:text-ink">
                          {s.text}
                        </span>
                      </button>
                    ))}
                  </div>
                </div>
                </>
              ) : (
                <div className="mx-auto flex max-w-thread flex-col gap-7">
                  {activeMessages.map((m) => {
                    const pdfLike = m.role === "assistant" && /pdf/i.test(m.content);
                    const artifact = m.artifacts?.[0];
                    if (m.role === "user") {
                      return (
                        <div
                          key={m._id}
                          className="rise flex max-w-[min(88%,560px)] flex-col items-end gap-1.5 self-end"
                        >
                          <div className="whitespace-pre-wrap rounded-[15px_15px_5px_15px] border border-line-strong bg-surface2 px-3.5 py-2.5 text-[14.5px] leading-relaxed text-ink shadow-[0_1px_0_rgba(255,255,255,.02)_inset]">
                            {m.content}
                          </div>
                          <time className="mono text-[10.5px] text-subtle">{timeOf(m.createdAt)}</time>
                        </div>
                      );
                    }
                    return (
                      <div key={m._id} className="rise flex gap-3">
                        <Mark size={27} />
                        <div className="min-w-0 flex-1">
                          <div className="mb-1.5 flex flex-wrap items-center gap-2">
                            <b className="text-[12.5px] font-semibold tracking-[-0.005em] text-ink">Nexus</b>
                            {m.routing && (
                              <span className="mono text-[10.5px] text-muted" title={m.routing.reason}>
                                {m.route} · {m.routing.source} · {m.routing.elapsedMs} ms
                              </span>
                            )}
                            {artifact?.modelUsed && (
                              <span className="rounded border border-line px-1.5 py-px text-[9.5px] uppercase tracking-[0.08em] text-subtle">
                                {artifact.modelUsed}
                              </span>
                            )}
                            <time className="mono text-[10.5px] text-subtle">{timeOf(m.createdAt)}</time>
                          </div>
                          <div className="prose-cortex">
                            <ReactMarkdown remarkPlugins={[remarkGfm]}>{m.content}</ReactMarkdown>
                          </div>
                          {!m.artifacts?.length && <CodePreview content={m.content} />}
                          {artifact && <ArtifactPanel artifact={artifact} />}
                          {pdfLike && (
                            <Button
                              variant="secondary"
                              size="sm"
                              icon={HiOutlineArrowDownTray}
                              className="mt-3"
                              onClick={() => handleDownloadPdf(m)}
                            >
                              Download PDF
                            </Button>
                          )}
                        </div>
                      </div>
                    );
                  })}

                  {errorPanel()}
                </div>
              )}

              {sending && (
                <div className="mx-auto mt-7 flex max-w-thread gap-3">
                  <Mark size={27} />
                  <div className="pt-1">
                    <LoadingAnimation />
                  </div>
                </div>
              )}
            </div>

            {/* ── composer ── */}
            <div
              className="relative z-[5] shrink-0 bg-bg px-4 pb-3 pt-2 sm:px-6"
            >
              <div className="pointer-events-auto mx-auto max-w-thread">
                <ContextBar className="mb-2" />
                <div
                  className="scroll-none mb-2 flex items-center gap-1 overflow-x-auto px-0.5 pb-1"
                  role="group"
                  aria-label="Agent"
                  style={{
                    WebkitMaskImage: "linear-gradient(to right, #000 92%, transparent)",
                    maskImage: "linear-gradient(to right, #000 92%, transparent)",
                  }}
                >
                  {AGENTS.map((agent) => (
                    <Pill
                      key={agent.id}
                      icon={agent.icon}
                      active={selectedAgent === agent.id}
                      onClick={() => setSelectedAgent(agent.id)}
                    >
                      {agent.label}
                    </Pill>
                  ))}
                </div>

                <form
                  onSubmit={(event) => {
                    event.preventDefault();
                    handleSend();
                  }}
                  className="rounded-2xl border border-line-strong bg-surface px-3 pb-2 pt-2.5 shadow-float transition-colors focus-within:border-brass-line focus-within:ring-[3px] focus-within:ring-brass-soft"
                >
                  {attachedFile && (
                    <div className="mb-2 flex items-center gap-2.5 rounded-lg border border-line bg-surface2 px-2.5 py-2">
                      {attachedFile.type === "application/pdf" ||
                      attachedFile.name?.toLowerCase().endsWith(".pdf") ? (
                        <HiOutlineDocumentText className="h-5 w-5 shrink-0 text-danger" aria-hidden="true" />
                      ) : previewUrl ? (
                        <img
                          src={previewUrl}
                          alt={attachedFile.name}
                          className="h-10 w-10 shrink-0 rounded-lg object-cover"
                        />
                      ) : (
                        <HiOutlinePhoto className="h-5 w-5 shrink-0 text-brass" aria-hidden="true" />
                      )}
                      <div className="min-w-0 flex-1">
                        <p className="truncate text-[12px] text-ink">{attachedFile.name}</p>
                        <p className="mono text-[10px] text-subtle">
                          {attachedFile.uploading
                            ? "Uploading…"
                            : `${Math.ceil((attachedFile.size || 0) / 1024)} KB`}
                        </p>
                      </div>
                      <IconButton label="Remove attached file" size="sm" onClick={clearAttachedFile}>
                        <HiOutlineXMark className="h-3.5 w-3.5" />
                      </IconButton>
                    </div>
                  )}

                  <textarea
                    ref={textareaRef}
                    value={input}
                    onChange={(event) => setInput(event.target.value)}
                    onKeyDown={(event) => {
                      if (event.key === "Enter" && !event.shiftKey) {
                        event.preventDefault();
                        handleSend();
                      }
                    }}
                    placeholder={
                      activeId
                        ? "Ask anything, or describe what to build…"
                        : "Start a new chat to begin…"
                    }
                    aria-label="Message"
                    rows={1}
                    disabled={sending || !activeId}
                    className="scroll-none block max-h-[140px] min-h-[26px] w-full resize-none bg-transparent px-0.5 pb-2 text-[14.5px] leading-relaxed text-ink outline-none placeholder:text-subtle disabled:opacity-60"
                  />

                  <div className="flex items-center gap-1">
                    <input
                      ref={fileInputRef}
                      type="file"
                      accept=".pdf,image/*"
                      className="hidden"
                      onChange={handleUpload}
                    />
                    <IconButton label="Attach a PDF or image" size="md" onClick={() => fileInputRef.current?.click()}>
                      <HiOutlinePaperClip className="h-4 w-4" />
                    </IconButton>
                    <div className="flex-1" />

                    <div className="relative" ref={modelMenuRef}>
                      <button
                        type="button"
                        disabled={!chatMenu && !localMenu}
                        onClick={() => setModelMenuOpen((value) => !value)}
                        aria-haspopup="true"
                        aria-expanded={modelMenuOpen}
                        aria-controls={modelMenuOpen ? "chat-model-menu" : undefined}
                        aria-label={`Model: ${modelLabel}`}
                        title={
                          selectedAgent === "local"
                            ? "Choose the local model"
                            : chatMenu
                              ? "Choose the chat model"
                              : "Routing is automatic for this agent"
                        }
                        className="inline-flex h-7 items-center gap-1.5 whitespace-nowrap rounded-[7px] border border-line bg-surface2 px-2 text-[10.5px] text-muted transition-colors hover:border-line-strong hover:text-ink disabled:cursor-default disabled:hover:border-line disabled:hover:text-muted"
                      >
                        <HiOutlineCpuChip className="h-3 w-3 text-brass" aria-hidden="true" />
                        <span className="mono max-w-[150px] truncate">{modelLabel}</span>
                        {(chatMenu || localMenu) && (
                          <HiOutlineChevronDown className="h-2.5 w-2.5" aria-hidden="true" />
                        )}
                      </button>

                      {modelMenuOpen && (chatMenu || localMenu) && (
                        <div
                          id="chat-model-menu"
                          role="group"
                          aria-labelledby="chat-model-menu-label"
                          className="absolute bottom-[calc(100%+6px)] right-0 z-30 w-60 overflow-hidden rounded-xl border border-line bg-elev p-1 shadow-float"
                        >
                          <p id="chat-model-menu-label" className="px-2.5 py-1.5 text-[11px] font-medium text-subtle">
                            {chatMenu ? "Chat models" : "Local models"}
                          </p>
                          {menuOptions.map((m) => {
                            const value = m.value;
                            const active = menuValue === value;
                            return (
                              <button
                                key={value}
                                type="button"
                                aria-pressed={active}
                                onClick={() => {
                                  if (chatMenu) setSelectedChatModel(value);
                                  else setSelectedLocalModel(value);
                                  setModelMenuOpen(false);
                                }}
                                className={cx(
                                  "flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-[11.5px] transition-colors",
                                  active ? "bg-brass-soft text-brass" : "text-muted hover:bg-surface2 hover:text-ink"
                                )}
                              >
                                <span className="mono min-w-0 flex-1 truncate">
                                  {m.label}
                                </span>
                                {active && <Dot tone="ok" />}
                              </button>
                            );
                          })}
                        </div>
                      )}
                    </div>

                    <button
                      type="submit"
                      disabled={!canSend}
                      aria-label="Send message"
                      className={cx(
                        "ml-1 grid h-8 w-8 shrink-0 place-items-center rounded-[9px] transition-colors duration-150",
                        canSend
                          ? "bg-brass text-brass-ink shadow-[0_1px_0_rgba(255,255,255,.2)_inset,0_6px_14px_-8px_var(--accent)] hover:bg-brass-hover active:translate-y-px"
                          : "bg-surface2 text-subtle"
                      )}
                    >
                      <HiOutlineArrowUp className="h-4 w-4" />
                    </button>
                  </div>
                </form>

                <p className="mt-2 hidden items-center justify-center gap-1.5 text-[10.5px] text-subtle sm:flex">
                  <kbd className="mono rounded border border-line border-b-2 bg-surface px-1 text-[9.5px] text-muted">
                    ↵
                  </kbd>
                  send
                  <span aria-hidden="true">·</span>
                  <kbd className="mono rounded border border-line border-b-2 bg-surface px-1 text-[9.5px] text-muted">
                    ⇧↵
                  </kbd>
                  newline
                  <span aria-hidden="true">·</span>
                  messages stay in this workspace
                </p>
              </div>
            </div>
          </>
        )}
      </main>
    </div>
  );
}

function SideLabel({ text, count, className }) {
  return (
    <div className={cx("flex items-center justify-between px-2 pb-1.5 pt-3.5", className)}>
      <span className="text-[10px] uppercase tracking-[0.12em] text-subtle">{text}</span>
      <span className="mono text-[10px] text-subtle">{count}</span>
    </div>
  );
}

function SideRow({ icon: Icon, title, accessibleTitle, active, onActivate, onDelete, deleteLabel }) {
  return (
    <div
      className={cx(
        "group relative flex h-[38px] items-center rounded-lg transition-colors duration-150",
        active
          ? "bg-brass-soft text-ink shadow-[inset_2px_0_0_var(--accent)]"
          : "text-muted hover:bg-surface2 hover:text-ink"
      )}
    >
      <button
        type="button"
        onClick={onActivate}
        className="flex h-full min-w-0 flex-1 items-center gap-2.5 rounded-lg px-2.5 text-left"
        aria-current={active ? "true" : undefined}
        aria-label={accessibleTitle}
      >
        <span
          className={cx(
            "grid h-[22px] w-[22px] shrink-0 place-items-center rounded-md transition-colors duration-150",
            active ? "bg-brass text-brass-ink" : "bg-surface2 text-subtle"
          )}
        >
          <Icon className="h-3 w-3" aria-hidden="true" />
        </span>
        <span className="min-w-0 flex-1 truncate text-[13px]">{title}</span>
      </button>
      <button
        type="button"
        onClick={onDelete}
        aria-label={deleteLabel}
        title="Delete"
        className="mr-1.5 grid h-6 w-6 shrink-0 place-items-center rounded-md text-subtle opacity-0 transition-[opacity,background-color,color] duration-150 hover:bg-surface3 hover:text-danger focus-visible:opacity-100 group-focus-within:opacity-100 group-hover:opacity-100 [@media(hover:none)]:opacity-100"
      >
        <HiOutlineTrash className="h-3 w-3" />
      </button>
    </div>
  );
}
