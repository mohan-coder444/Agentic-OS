// Request schemas for the agent service (spec §4.2).
//
// Every route that takes input validates it here, before the handler runs.
// The owner is never read from the body: it comes from the gateway's
// `x-user-id` header, which the gateway sets from the verified session.
//
// zod strips unknown keys by default, so a body carrying `userId` or `role`
// is accepted but those keys never reach a handler.

import { z } from "zod";
import { validateDefinition } from "./projects/definition.js";

const MAX_PROMPT = 20000;
const MAX_EXTRACTED = 500000;
const MAX_MODEL = 200;
const MAX_FILE_NAME = 255;

// The agents the router knows. `image_gen` is a legacy alias the router
// still maps to `image`.
const AGENT_NAMES = [
  "auto",
  "chat",
  "local",
  "search",
  "coding",
  "pdf",
  "ppt",
  "image",
  "image_gen",
  "pdf-rag",
  "image-analyzer",
];

// The file types the upload route can produce, plus `reference` and `ppt`
// which the spec allows for documents attached in the Build view.
const FILE_TYPES = ["pdf", "pptx", "ppt", "image", "reference"];

// A file name may not contain a path separator, a control character, or be
// `.` or `..`. Spaces and non-ASCII letters are allowed: the Build view
// sends the original file name (`BuildView.jsx:191`).
const fileName = z
  .string()
  .min(1)
  .max(MAX_FILE_NAME)
  .refine((v) => !/[/\\]/.test(v), "fileName must not contain a path separator")
  .refine((v) => !/[\u0000-\u001f]/.test(v), "fileName must not contain control characters")
  .refine((v) => v !== "." && v !== "..", "fileName must not be a directory reference");

const objectId = z
  .string()
  .regex(/^[0-9a-f]{24}$/i, "must be a 24-character hex id");

const text = (max) => z.string().min(1).max(max).refine((v) => v.trim().length > 0);
const workspaceContext = z.strictObject({
  skills: z.array(z.strictObject({ name: text(100), body: text(6000) })).max(3),
  toolResult: z.strictObject({ label: text(100), text: text(8000) }).optional(),
}).optional();

export const generateBodySchema = z.strictObject({
  prompt: text(4000),
  workspaceContext,
  definition: z.unknown().transform((value, ctx) => {
    try {
      return validateDefinition(value);
    } catch {
      ctx.addIssue({ code: "custom", message: "Invalid starting definition." });
      return z.NEVER;
    }
  }).optional(),
});

export const runBodySchema = z
  .object({
    prompt: z.string().min(1).max(MAX_PROMPT),
    workspaceContext,
    agent: z
      .string()
      .transform((v) => v.trim().toLowerCase())
      .pipe(z.enum(AGENT_NAMES))
      .optional(),
    model: z.string().max(MAX_MODEL).optional(),
    conversationId: objectId.optional(),
    // An edit of a saved website: paired fields only, resolved and saved by
    // the controller. No files travel in this body — the server fetches the
    // current saved files itself, so client-supplied source is never used.
    buildId: objectId.optional(),
    expectedVersion: z.number().int().positive().optional(),
    fileName: fileName.optional(),
    fileType: z.enum(FILE_TYPES).optional(),
    extractedText: z.string().max(MAX_EXTRACTED).optional(),
    retry: z.boolean().optional().default(false),
  })
  .superRefine((body, ctx) => {
    // Refused here, before the prompt is stored, rather than dropping the context.
    if (body.workspaceContext && ["pdf", "ppt", "image", "image_gen"].includes(body.agent)) {
      ctx.addIssue({
        code: z.ZodIssueCode.custom,
        path: ["workspaceContext"],
        message: "PDF, slide and image agents can't use selected skills or a tool result. Clear them, or choose Chat, Local or Coding.",
      });
    }
    // Website edits arrive as a paired buildId + expectedVersion on an
    // explicit coding request with no conversation. Anything else is a
    // misdirected edit field, refused here before it can reach a handler.
    const hasBuildId = body.buildId !== undefined;
    const hasExpectedVersion = body.expectedVersion !== undefined;
    if (hasBuildId !== hasExpectedVersion) {
      ctx.addIssue({
        code: z.ZodIssueCode.custom,
        path: [hasBuildId ? "expectedVersion" : "buildId"],
        message: "buildId and expectedVersion must be sent together to edit a saved website.",
      });
    }
    if (hasBuildId || hasExpectedVersion) {
      if (body.conversationId) {
        ctx.addIssue({
          code: z.ZodIssueCode.custom,
          path: ["buildId"],
          message: "A saved website edit cannot be part of a conversation. Remove the conversation, or start a new build.",
        });
      }
      if (body.agent !== "coding") {
        ctx.addIssue({
          code: z.ZodIssueCode.custom,
          path: ["agent"],
          message: "Editing a saved website needs the coding agent. Choose Coding, then send the edit again.",
        });
      }
    }
    if (body.agent === "image-analyzer" && !body.fileName) {
      ctx.addIssue({
        code: z.ZodIssueCode.custom,
        path: ["fileName"],
        message: "fileName is required for the image-analyzer agent",
      });
    }
  });

// Metadata values must be flat: the vector store writes them to Chroma,
// which rejects nested objects.
const metadata = z
  .record(
    z.string(),
    z.union([z.string().max(1000), z.number(), z.boolean()])
  )
  .refine((m) => Object.keys(m).length <= 20, "metadata may have at most 20 keys");

export const vectorIngestSchema = z
  .object({
    content: z.string().max(100000).optional(),
    documents: z
      .array(
        // A document carries its text in `content` or `pageContent` — one of
        // the two is required (spec §4.2). A document with neither would
        // reach the embedder as `undefined`.
        z
          .object({
            content: z.string().max(100000).optional(),
            pageContent: z.string().max(100000).optional(),
            metadata: metadata.optional(),
          })
          .refine(
            (d) =>
              (typeof d.content === "string" && d.content.length > 0) ||
              (typeof d.pageContent === "string" && d.pageContent.length > 0),
            { message: "content or pageContent is required" }
          )
      )
      // An empty list is not a list: the route prefers `documents` over
      // `content`, so `{content, documents: []}` would ingest nothing and
      // still answer 200. The spec says 1–100 items.
      .min(1)
      .max(100)
      .optional(),
    metadata: metadata.optional(),
  })
  .refine(
    (body) =>
      (typeof body.content === "string" && body.content.length > 0) ||
      (Array.isArray(body.documents) && body.documents.length > 0),
    { message: "content or documents is required" }
  );

export const vectorSearchSchema = z.object({
  query: z.string().min(1).max(2000),
  k: z.coerce.number().int().min(1).max(20).default(3),
});
