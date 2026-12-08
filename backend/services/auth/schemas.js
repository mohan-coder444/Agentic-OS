// Request schemas for the auth service (spec §4.2).
//
// A Google ID token is a few kilobytes at most. The cap stops a caller from
// using the sign-in route as free storage.

import { z } from "zod";

export const authSchemas = {
  googleLogin: {
    body: z.object({
      idToken: z.string().min(1).max(8192),
    }),
  },
};
