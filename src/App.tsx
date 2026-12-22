import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

type Status = {
  vm_state: string;
  tailscale_online: boolean;
  exit_node_active: boolean;
  public_ip: string;
};

type Progress = { step: string; message: string };

export default function App() {
  const [status, setStatus] = useState<Status | null>(null);
  const [log, setLog] = useState("Ready");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");

  async function refresh() {
    setError("");
    try {
      setStatus(await invoke<Status>("get_status"));
    } catch (e) {
      setError(String(e));
    }
  }

  async function runAction(cmd: "connect_session" | "disconnect_session") {
    setBusy(true);
    setError("");
    try {
      const res = await invoke<Status>(cmd);
      setStatus(res);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  }

  useEffect(() => {
    refresh();
    let active = true;
    const unlistenPromise = listen<Progress>("session-progress", (e) => {
      if (active) setLog(e.payload.message);
    });
    return () => {
      active = false;
      unlistenPromise.then((u) => u());
    };
  }, []);

  return (
    <main
      style={{
        padding: 20,
        fontFamily: "system-ui, sans-serif",
        background: "#0f1117",
        color: "#f3f4f6",
        minHeight: "100vh",
        boxSizing: "border-box",
      }}
    >
      <h2 style={{ margin: "0 0 12px", fontSize: 18 }}>azure-au-launcher</h2>

      <div style={{ fontSize: 14, lineHeight: 1.7 }}>
        <div>
          VM: <b>{status?.vm_state ?? "..."}</b>
        </div>
        <div>
          Tailscale:{" "}
          <b>
            {status?.exit_node_active
              ? "Exit node active"
              : status?.tailscale_online
              ? "Online"
              : "Offline"}
          </b>
        </div>
        <div>
          Public IP: <code>{status?.public_ip ?? "..."}</code>
        </div>
      </div>

      <p style={{ color: "#9ca3af", fontSize: 13, minHeight: 20, margin: "12px 0" }}>
        {log}
      </p>

      {error && (
        <pre
          style={{
            color: "#fca5a5",
            background: "#2a1414",
            padding: 8,
            borderRadius: 6,
            whiteSpace: "pre-wrap",
            fontSize: 12,
            margin: "0 0 12px",
          }}
        >
          {error}
        </pre>
      )}

      <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
        <button
          disabled={busy}
          onClick={() => runAction("connect_session")}
          style={{ padding: "8px 12px", cursor: busy ? "wait" : "pointer" }}
        >
          Connect + Open Browser
        </button>
        <button
          disabled={busy}
          onClick={() => runAction("disconnect_session")}
          style={{ padding: "8px 12px", cursor: busy ? "wait" : "pointer" }}
        >
          Disconnect &amp; Deallocate
        </button>
        <button
          disabled={busy}
          onClick={refresh}
          style={{ padding: "8px 12px", cursor: busy ? "wait" : "pointer" }}
        >
          Refresh
        </button>
      </div>
    </main>
  );
}

