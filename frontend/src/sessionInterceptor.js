// Signs the app out when the gateway says the session is gone — logged out
// elsewhere, expired, or Redis restarted. Without this the app stays on the
// workspace and every action fails with an error (spec §4.6). The boot probe
// is excluded: App.jsx handles its own failure.
export function installSessionInterceptor(api, onSignedOut) {
  return api.interceptors.response.use(
    (response) => response,
    (error) => {
      const status = error?.response?.status;
      const url = error?.config?.url || "";
      if (status === 401 && !url.startsWith("/auth/me")) onSignedOut();
      return Promise.reject(error);
    }
  );
}
