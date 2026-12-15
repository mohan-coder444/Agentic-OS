import express from "express";
import { listConversations, createConversation, deleteConversation, getMessages, addMessage } from "../controllers/chatController.js";
import { listBuildSessions, createBuildSession, getBuildSession, getBuildVersion, appendBuildVersion, restoreBuildVersion, deleteBuildSession } from "../controllers/buildSessionController.js";
import { validate } from "../../../shared/http/validate.mjs";
import { chatSchemas } from "../schemas.js";

const router = express.Router();

router.get("/api", (req, res) => res.json({ message: "Hello from Chat" }));

router.get("/conversations", listConversations);
router.post("/conversations", validate(chatSchemas.createConversation), createConversation);
router.delete("/conversations/:id", validate(chatSchemas.conversationId), deleteConversation);
router.get("/conversations/:id/messages", validate(chatSchemas.conversationId), getMessages);
router.post(
  "/conversations/:id/messages",
  validate({ params: chatSchemas.conversationId.params, body: chatSchemas.addMessage.body }),
  addMessage
);

// Build sessions — same shape as conversations but for the IDE view.
// Frontend list omits `files` and `history` (see controller comment).
// Appending a version is agent-only; restore is a normal signed-in action.
router.get("/builds", listBuildSessions);
router.post("/builds", validate(chatSchemas.createBuild), createBuildSession);
router.get("/builds/:id", validate(chatSchemas.conversationId), getBuildSession);
router.get("/builds/:id/versions/:version", validate(chatSchemas.buildVersionParams), getBuildVersion);
router.post(
  "/builds/:id/versions",
  validate({ params: chatSchemas.conversationId.params, body: chatSchemas.appendBuildVersion.body }),
  appendBuildVersion
);
router.post(
  "/builds/:id/restore",
  validate({ params: chatSchemas.conversationId.params, body: chatSchemas.restoreBuild.body }),
  restoreBuildVersion
);
router.delete("/builds/:id", validate(chatSchemas.conversationId), deleteBuildSession);

export default router;
