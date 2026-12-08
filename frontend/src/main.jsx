import React from "react";
import ReactDOM from "react-dom/client";
import { Provider } from "react-redux";
import { store } from "./store";
import App from "./App";
import { ThemeProvider } from "./ui/theme";
import { ToastProvider } from "./ui/toast";
import { ConfirmProvider } from "./ui/confirm";
import api from "./axios";
import { installSessionInterceptor } from "./sessionInterceptor";
import { clearUserData } from "./slices/userSlice";

// Fonts ship with the bundle — no network request, no swap flash.
import "@fontsource-variable/geist";
import "@fontsource-variable/geist-mono";
import "@fontsource/instrument-serif/400.css";
import "@fontsource/instrument-serif/400-italic.css";
import "./index.css";

installSessionInterceptor(api, () => store.dispatch(clearUserData()));

ReactDOM.createRoot(document.getElementById("root")).render(
  <Provider store={store}>
    <ThemeProvider>
      <ToastProvider>
        <ConfirmProvider>
          <App />
        </ConfirmProvider>
      </ToastProvider>
    </ThemeProvider>
  </Provider>
);
