// One source of truth for the Firebase web configuration.
//
// The app bundle and the browser sign-in page are separate entries, and both
// have to talk to the same Firebase project: the page mints the ID token, and
// the app exchanges it at /auth/google. A second copy of these values would
// drift silently and produce a sign-in that authenticates against one project
// and is verified against another.
//
// Values come from your Firebase WEB app config (Firebase console > Project
// Settings). Client env vars MUST be prefixed with VITE_ and are read through
// import.meta.env.
export const firebaseConfig = {
  apiKey: import.meta.env.VITE_FIREBASE_API_KEY,
  authDomain: import.meta.env.VITE_FIREBASE_AUTH_DOMAIN,
  projectId: import.meta.env.VITE_FIREBASE_PROJECT_ID,
  storageBucket: import.meta.env.VITE_FIREBASE_STORAGE_BUCKET,
  messagingSenderId: import.meta.env.VITE_FIREBASE_MESSAGING_SENDER_ID,
  appId: import.meta.env.VITE_FIREBASE_APP_ID,
};
