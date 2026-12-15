import { createSlice } from "@reduxjs/toolkit";

// State for the Build view: saved sessions, currently loaded artifact, model
// choice, and the model registry fetched from the agent service.
//
// Kept separate from chatSlice because Build sessions and chat conversations
// have different shapes and different persistence models. Sharing state
// between them would force awkward if-checks all over the UI.
//
// One sidebar row per website: `builds` holds metadata-only summaries (the
// wire list rows, which never carry files), `buildsById` caches the latest
// full detail per site, and `versionsById` caches older snapshots viewed in
// the version picker without clobbering that latest detail. `selectionEpoch`
// increments on every selection change — even re-selecting the value already
// selected — so an in-flight request started from a blank "New build" state
// can tell that the user started over (the id stayed null).
const builderSlice = createSlice({
  name: "builder",
  initialState: {
    // List rows shown in the sidebar. Comes from GET /chat/builds without the
    // heavy `files` field (see backend controller for why).
    builds: [],
    // Currently loaded build in the IDE. `null` = new/empty state.
    activeBuildId: null,
    selectionEpoch: 0,
    // In-memory cache of full latest builds (with files) keyed by _id.
    // Populated as the user clicks around so we don't refetch. Purged on
    // delete. Older viewed snapshots live in `versionsById` instead.
    buildsById: {},
    versionsById: {},
    // Curated model list from GET /agent/models. Fetched once on mount.
    models: [],
    // Hosted chat models from the same response: the supported explicit
    // choices for editing a saved site.
    chatModels: [],
    // Which model to use for the next generation. "auto" uses the fallback
    // chain, anything else forces a specific model.
    selectedModel: "auto",
  },
  reducers: {
    setBuilds: (state, action) => {
      state.builds = action.payload;
    },
    // Called after a fresh generation. Prepends so newest is on top, and
    // sets it active so the IDE loads the just-generated artifact. An
    // existing row (the same website saved again) is replaced in place, so
    // the sidebar always keeps one row per website and no files leak into
    // the metadata-only list rows.
    addBuild: (state, action) => {
      const build = action.payload;
      upsertBuildRow(state, build);
      state.activeBuildId = build._id;
      state.selectionEpoch += 1;
      if (build.files) state.buildsById[build._id] = build;
    },
    // A saved edit or restore of an existing website. Same one-row upsert
    // and latest-detail cache as `addBuild`, but it never changes the
    // selection: applying a late or background save must not steal the site
    // the user is looking at.
    applySavedBuild: (state, action) => {
      const build = action.payload;
      if (!build?._id) return;
      upsertBuildRow(state, build);
      if (build.files) state.buildsById[build._id] = build;
    },
    removeBuild: (state, action) => {
      const id = action.payload;
      state.builds = state.builds.filter((b) => b._id !== id);
      if (state.activeBuildId === id) {
        state.activeBuildId = null;
        state.selectionEpoch += 1;
      }
      delete state.buildsById[id];
      delete state.versionsById[id];
    },
    setActiveBuildId: (state, action) => {
      state.activeBuildId = action.payload;
      state.selectionEpoch += 1;
    },
    // Cache a fully hydrated latest build (with files). Called after
    // GET /builds/:id.
    cacheBuild: (state, action) => {
      const build = action.payload;
      if (build?._id) state.buildsById[build._id] = build;
    },
    // Cache one viewed snapshot (GET /builds/:id/versions/:version). The
    // latest detail in `buildsById` is left untouched.
    cacheBuildVersion: (state, action) => {
      const build = action.payload;
      if (!build?._id) return;
      const version = Number(build.version);
      if (!Number.isInteger(version) || version < 1) return;
      if (!state.versionsById[build._id]) state.versionsById[build._id] = {};
      state.versionsById[build._id][version] = build;
    },
    setModels: (state, action) => {
      state.models = action.payload;
    },
    setChatModels: (state, action) => {
      state.chatModels = action.payload;
    },
    setSelectedModel: (state, action) => {
      state.selectedModel = action.payload;
    },
  },
});

// Metadata-only list row for a full build detail: id, title and the latest
// version fields, never files or history. Replaces the existing row in
// place (one row per website, original order and title preserved by the
// server's own fields) or prepends a new website.
function upsertBuildRow(state, build) {
  const row = {
    _id: build._id,
    title: build.title,
    version: build.version ?? 1,
    prompt: build.prompt,
    modelUsed: build.modelUsed,
    updatedAt: build.updatedAt,
    createdAt: build.createdAt,
    ...(build._ephemeral ? { _ephemeral: true } : {}),
  };
  const idx = state.builds.findIndex((b) => b._id === build._id);
  if (idx >= 0) state.builds[idx] = { ...state.builds[idx], ...row };
  else state.builds.unshift(row);
}

export const {
  setBuilds,
  addBuild,
  applySavedBuild,
  removeBuild,
  setActiveBuildId,
  cacheBuild,
  cacheBuildVersion,
  setModels,
  setChatModels,
  setSelectedModel,
} = builderSlice.actions;

export default builderSlice.reducer;
