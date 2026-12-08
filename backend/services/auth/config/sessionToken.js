import jwt from "jsonwebtoken";
import { SESSION_TTL_SECONDS } from "../../../shared/redis/sessions.js";

// Sign-in: record the session first, then sign a token that names it.
// If the store fails, this throws and no token exists — a user is never
// signed in without a session record (spec §4.1).
export async function issueSessionToken({ user, store, secret }) {
  const userId = user._id.toString();
  const sid = await store.create(userId);
  return jwt.sign(
    { userId, name: user.name, email: user.email, avatar: user.avatar, sid },
    secret,
    { expiresIn: SESSION_TTL_SECONDS }
  );
}

// Logout: the signature must be genuine (otherwise a forged token could end
// someone else's session), but an expired token may still end its session.
export async function endSession({ token, store, secret }) {
  if (!token) return false;
  let payload;
  try {
    payload = jwt.verify(token, secret, { ignoreExpiration: true });
  } catch {
    return false;
  }
  if (!payload?.sid) return false;
  await store.remove(payload.sid);
  return true;
}
