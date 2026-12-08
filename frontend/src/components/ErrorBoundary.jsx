import { Component } from "react";
import { HiOutlineArrowPath, HiOutlineExclamationTriangle } from "react-icons/hi2";

// Catches render crashes in a tab and shows the actual error instead of a
// blank page. If you ever see this box, screenshot it — it names the culprit.
export default class ErrorBoundary extends Component {
  constructor(props) {
    super(props);
    this.state = { error: null };
  }

  static getDerivedStateFromError(error) {
    return { error };
  }

  componentDidCatch(error, info) {
    console.error(`[${this.props.name || "view"}] crashed:`, error, info?.componentStack);
  }

  render() {
    if (this.state.error) {
      return (
        <div className="h-full overflow-y-auto bg-bg px-5 py-10">
          <div className="mx-auto max-w-lg rounded-xl border border-line bg-surface p-5 shadow-card">
            <span className="grid h-9 w-9 place-items-center rounded-lg border border-line bg-bg text-danger">
              <HiOutlineExclamationTriangle className="h-4 w-4" aria-hidden="true" />
            </span>
            <h2 className="mt-3 text-[14px] font-semibold text-ink">
              {this.props.name || "This view"} crashed
            </h2>
            <p className="mt-1 text-[12px] leading-relaxed text-muted">
              The rest of the app is still running. Retry the view, or reload the page if it keeps
              happening.
            </p>
            <pre className="mt-3 max-h-56 overflow-auto whitespace-pre-wrap break-all rounded-lg border border-line bg-bg p-3 font-mono text-[11px] leading-relaxed text-danger">
              {String(this.state.error?.message || this.state.error)}
            </pre>
            <div className="mt-4 flex flex-wrap gap-2">
              <button
                type="button"
                onClick={() => this.setState({ error: null })}
                className="inline-flex h-8 items-center gap-1.5 rounded-lg border border-line bg-surface2 px-3 text-[12px] font-medium text-ink transition-colors hover:bg-surface3"
              >
                <HiOutlineArrowPath className="h-3.5 w-3.5" aria-hidden="true" />
                Retry
              </button>
              <button
                type="button"
                onClick={() => window.location.reload()}
                className="inline-flex h-8 items-center rounded-lg px-3 text-[12px] font-medium text-muted transition-colors hover:bg-surface2 hover:text-ink"
              >
                Reload page
              </button>
            </div>
          </div>
        </div>
      );
    }
    return this.props.children;
  }
}
