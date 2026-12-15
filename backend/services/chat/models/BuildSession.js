import mongoose from "mongoose";

// A single file inside a build artifact. Same shape the frontend already
// expects (see BuildView.jsx and ArtifactPanel.jsx).
const fileSchema = new mongoose.Schema(
  {
    name: { type: String, required: true },
    content: { type: String, required: true },
  },
  { _id: false }
);

// A full snapshot of one earlier version: what the top-level fields held
// while that version was the latest. Appended to `history` whenever a new
// version is saved; never evicted to make room.
const buildSnapshotSchema = new mongoose.Schema(
  {
    version: { type: Number, required: true, min: 1 },
    prompt: { type: String, required: true },
    modelUsed: { type: String, default: "auto" },
    files: { type: [fileSchema], default: [] },
    updatedAt: { type: Date, default: Date.now },
  },
  { _id: false }
);

// One build session = one website and its versions. Separate from
// Conversation because it's a fundamentally different shape (single artifact
// vs many messages) and users expect them to live in different sidebars.
// The latest version's prompt/files/modelUsed stay at the top level;
// `history` keeps every earlier full snapshot. Documents created before
// versioning have no `version`/`history` fields in MongoDB and read as
// version 1 (see backend/shared/buildVersions.mjs).
const buildSessionSchema = new mongoose.Schema(
  {
    userId: { type: String, required: true, index: true },
    // Short human-readable title derived from the prompt (first ~60 chars).
    // Same convention as Conversation.title.
    title: { type: String, default: "Untitled build" },
    // Full prompt text kept so users can see what they asked for.
    prompt: { type: String, required: true },
    // Model that produced the artifact. Free-text so we can log auto-selected
    // provider (e.g. "auto:bedrock") alongside explicit ("claude-sonnet-4").
    modelUsed: { type: String, default: "auto" },
    // The generated files of the latest version. Single artifact per session,
    // keeps the shape flat.
    files: { type: [fileSchema], default: [] },
    // Latest version number. New documents are version 1.
    version: { type: Number, default: 1, min: 1 },
    // Earlier full snapshots, oldest first.
    history: { type: [buildSnapshotSchema], default: [] },
  },
  { timestamps: true }
);

const BuildSession = mongoose.model("BuildSession", buildSessionSchema);
export default BuildSession;
