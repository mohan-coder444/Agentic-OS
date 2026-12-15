// Request schemas for the chat service (spec §4.2).
//
// The chat service stores what the agent service sends it. It never trusts
// a browser: the gateway strips `x-from-agent`, so only the agent service
// can reach the message-writing route.

import { z } from "zod";

const MAX_TITLE = 200;
const MAX_PROMPT = 20000;
const MAX_CONTENT = 1000000;
const MAX_FILES = 50;

const objectId = z.string().regex(/^[0-9a-f]{24}$/i, "must be a 24-character hex id");

const buildFile = z.object({
  name: z.string().min(1).max(200),
  content: z.string().max(MAX_CONTENT),
});

export const chatSchemas = {
  createConversation: {
    body: z.object({
      title: z.string().max(MAX_TITLE).optional(),
    }),
  },
  conversationId: {
    params: z.object({ id: objectId }),
  },
  createBuild: {
    body: z.object({
      prompt: z.string().min(1).max(MAX_PROMPT),
      files: z.array(buildFile).max(MAX_FILES).optional(),
      modelUsed: z.string().max(MAX_TITLE).optional(),
      title: z.string().max(MAX_TITLE).optional(),
    }),
  },
  // Agent-only append of a new version to an existing build. The caller must
  // name the version its files were produced from; a mismatch is a 409.
  appendBuildVersion: {
    body: z.object({
      expectedVersion: z.number().int().positive(),
      prompt: z.string().min(1).max(MAX_PROMPT),
      files: z.array(buildFile).max(MAX_FILES).optional(),
      modelUsed: z.string().max(MAX_TITLE).optional(),
    }),
  },
  // Restore copies an earlier snapshot into a brand-new latest version.
  restoreBuild: {
    body: z.object({
      expectedVersion: z.number().int().positive(),
      version: z.number().int().positive(),
    }),
  },
  buildVersionParams: {
    params: z.object({
      id: objectId,
      version: z.coerce.number().int().positive(),
    }),
  },
  // The agent service writes a message with the assistant's artifacts
  // attached. The artifact shape is the same as a build's files.
  addMessage: {
    body: z.object({
      content: z.string().min(1).max(MAX_CONTENT),
      artifacts: z
        .array(
          z.object({
            id: z.number().optional(),
            type: z.string().max(50).optional(),
            files: z.array(buildFile).max(MAX_FILES).optional(),
          })
        )
        .max(10)
        .optional(),
    }),
  },
};
