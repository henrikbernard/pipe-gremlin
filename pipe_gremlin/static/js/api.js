// API client & Server-Sent Events (SSE) live stream

let currentRole = "engineer";
let currentActor = "engineer@foundry";

export function setAuthContext(role) {
  currentRole = role || "engineer";
  currentActor = `${currentRole}@foundry`;
}

export function getAuthRole() {
  return currentRole;
}

export async function api(path, options = {}) {
  const headers = {
    "Content-Type": "application/json",
    "X-PG-Role": currentRole,
    "X-PG-Actor": currentActor,
    ...(options.headers || {}),
  };
  const res = await fetch(path, {
    ...options,
    headers,
    body: options.body !== undefined && typeof options.body !== "string"
      ? JSON.stringify(options.body)
      : options.body,
  });
  const text = await res.text();
  let data = null;
  try {
    data = text ? JSON.parse(text) : {};
  } catch {
    data = { raw: text };
  }
  if (!res.ok) {
    const err = new Error(data?.error || `HTTP ${res.status}`);
    err.status = res.status;
    err.data = data;
    throw err;
  }
  return data;
}

export function connectSSE(onEvent, onStatus) {
  let es = null;
  let retryTimer = null;

  function open() {
    if (es) es.close();
    es = new EventSource("/api/events");
    es.onopen = () => onStatus?.(true);
    es.onmessage = (ev) => {
      try {
        const parsed = JSON.parse(ev.data);
        onEvent?.(parsed);
      } catch {
        // ignore heartbeat/parse glitches
      }
    };
    es.onerror = () => {
      onStatus?.(false);
      es.close();
      clearTimeout(retryTimer);
      retryTimer = setTimeout(open, 2500);
    };
  }

  open();
  return () => {
    clearTimeout(retryTimer);
    if (es) es.close();
  };
}
