// Node sidecar adapter for the gkh-adapter/1.0 protocol.
// Uses only Node stdlib readline for line framing and requests all external
// work through host-brokered host/exec callbacks. No filesystem, network, or
// process-spawning APIs are used.

import readline from "node:readline";

const PROTOCOL_VERSION = "gkh-adapter/1.0";
const ADAPTER_ID = "node-gitops";
const MAX_LINE_BYTES = 8388608;
const HOST_EXEC_METHOD = "host/exec";

class AdapterError extends Error {
  constructor(code, message, rpcCode = -32000) {
    super(message);
    this.code = code;
    this.message = message;
    this.rpcCode = rpcCode;
  }
}

function compareCodePoints(a, b) {
  const ai = a[Symbol.iterator]();
  const bi = b[Symbol.iterator]();
  for (;;) {
    const an = ai.next();
    const bn = bi.next();
    if (an.done && bn.done) return 0;
    if (an.done) return -1;
    if (bn.done) return 1;
    const ac = an.value.codePointAt(0);
    const bc = bn.value.codePointAt(0);
    if (ac < bc) return -1;
    if (ac > bc) return 1;
  }
}

function quoteString(value) {
  let out = '"';
  for (let i = 0; i < value.length; i += 1) {
    const code = value.charCodeAt(i);
    if (code === 0x22) {
      out += '\\"';
    } else if (code === 0x5c) {
      out += "\\\\";
    } else if (code === 0x08) {
      out += "\\b";
    } else if (code === 0x0c) {
      out += "\\f";
    } else if (code === 0x0a) {
      out += "\\n";
    } else if (code === 0x0d) {
      out += "\\r";
    } else if (code === 0x09) {
      out += "\\t";
    } else if (code < 0x20 || code > 0x7e) {
      out += "\\u" + code.toString(16).padStart(4, "0");
    } else {
      out += value[i];
    }
  }
  return out + '"';
}

function canonicalStringify(value) {
  if (value === null) return "null";
  const kind = typeof value;
  if (kind === "boolean") return value ? "true" : "false";
  if (kind === "number") {
    if (!Number.isFinite(value)) {
      throw new Error("non-finite number in canonical JSON");
    }
    return String(value);
  }
  if (kind === "string") return quoteString(value);
  if (Array.isArray(value)) {
    return "[" + value.map((item) => canonicalStringify(item)).join(",") + "]";
  }
  if (kind === "object") {
    const keys = Object.keys(value).sort(compareCodePoints);
    const parts = [];
    for (const key of keys) {
      const item = value[key];
      if (item === undefined) continue;
      parts.push(quoteString(key) + ":" + canonicalStringify(item));
    }
    return "{" + parts.join(",") + "}";
  }
  throw new Error("unsupported JSON value");
}

function isPlainObject(value) {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

function manifest() {
  const requiredPermissions = {
    exec: ["git"],
    fs_read: [],
    fs_write: [],
    network: [],
  };
  return {
    protocol_version: PROTOCOL_VERSION,
    adapter: {
      id: ADAPTER_ID,
      language: "javascript",
      transport: "stdio-jsonrpc",
    },
    verbs: {
      git_status: {
        summary:
          "git_status(path='.') -> read-only receipted git status (porcelain -b); path must be inside workspace",
        keywords: [
          "git",
          "status",
          "repository",
          "working tree",
          "branch",
          "dirty",
          "changes",
        ],
        input_schema: {
          type: "object",
          properties: {
            path: {
              type: "string",
              minLength: 1,
              default: ".",
              description: "Directory inside the workspace to run git status in.",
            },
          },
          required: [],
          additionalProperties: false,
        },
        output_schema: {
          type: "object",
          properties: {
            available: { type: "boolean" },
            path: { type: "string" },
            status: { type: "string" },
            error: { type: "string" },
          },
          required: ["available", "path", "status"],
          additionalProperties: false,
        },
        required_permissions: {
          exec: ["git"],
          fs_read: [],
          fs_write: [],
          network: [],
        },
      },
    },
    requested_permissions: requiredPermissions,
    limits: { max_output_bytes: 1048576 },
  };
}

let initialized = false;
let shutdownRequested = false;
let callbackCounter = 0;
const cancelledIds = new Set();
const callbackWaiters = new Map();

function sendMessage(message) {
  process.stdout.write(canonicalStringify(message) + "\n");
}

function sendResult(id, result) {
  sendMessage({ jsonrpc: "2.0", id, result });
}

function sendError(id, rpcCode, code, message) {
  let text = typeof message === "string" && message.length > 0 ? message : "adapter failure";
  if (!text.startsWith(code + ": ")) {
    text = code + ": " + text;
  }
  sendMessage({
    jsonrpc: "2.0",
    id,
    error: { code: rpcCode, message: text, data: { code } },
  });
}

function waitForCallback(callbackId) {
  return new Promise((resolve) => {
    callbackWaiters.set(callbackId, resolve);
  });
}

async function hostExec(argv, cwd) {
  callbackCounter += 1;
  const callbackId = "cb-" + String(callbackCounter);
  const params = { argv: argv.slice() };
  if (cwd !== undefined && cwd !== null) {
    params.cwd = cwd;
  }
  const waiter = waitForCallback(callbackId);
  sendMessage({
    jsonrpc: "2.0",
    id: callbackId,
    method: HOST_EXEC_METHOD,
    params,
  });
  const response = await waiter;
  if (!isPlainObject(response)) {
    throw new AdapterError("PROTOCOL_ERROR", "malformed callback response");
  }
  if ("error" in response) {
    const err = response.error;
    const data = isPlainObject(err) && isPlainObject(err.data) ? err.data : {};
    const code = typeof data.code === "string" && data.code.length > 0 ? data.code : "ADAPTER_ERROR";
    let text = isPlainObject(err) && typeof err.message === "string" && err.message.length > 0
      ? err.message
      : "host/exec failed";
    if (!text.startsWith(code + ": ")) {
      text = code + ": " + text;
    }
    throw new AdapterError(code, text);
  }
  const result = response.result;
  if (!isPlainObject(result)) {
    throw new AdapterError("ADAPTER_ERROR", "malformed host/exec result");
  }
  if (result.ok !== true) {
    if (isPlainObject(result.error) && typeof result.error.code === "string" && result.error.code.length > 0) {
      const code = result.error.code;
      let text = typeof result.error.message === "string" && result.error.message.length > 0
        ? result.error.message
        : "host/exec failed";
      if (!text.startsWith(code + ": ")) {
        text = code + ": " + text;
      }
      throw new AdapterError(code, text);
    }
    throw new AdapterError("ADAPTER_ERROR", "host/exec result not ok");
  }
  return result;
}

function validateArgs(args) {
  if (!isPlainObject(args)) {
    throw new AdapterError("INVALID_ARGS", "args must be a JSON object");
  }
  for (const key of Object.keys(args)) {
    if (key !== "path") {
      throw new AdapterError("INVALID_ARGS", "unknown args key: " + key);
    }
  }
  if (!Object.prototype.hasOwnProperty.call(args, "path")) {
    return ".";
  }
  const path = args.path;
  if (typeof path !== "string" || path.length === 0 || path.includes("\u0000")) {
    throw new AdapterError("INVALID_ARGS", "path must be a non-empty string without NUL");
  }
  return path;
}

function initialize(params) {
  if (!isPlainObject(params)) {
    throw new AdapterError("PROTOCOL_ERROR", "initialize params must be an object");
  }
  if (params.protocol_version !== PROTOCOL_VERSION) {
    throw new AdapterError(
      "PROTOCOL_ERROR",
      "unsupported protocol_version " + JSON.stringify(params.protocol_version)
    );
  }
  initialized = true;
  return {
    ok: true,
    protocol_version: PROTOCOL_VERSION,
    adapter_id: ADAPTER_ID,
  };
}

async function invoke(requestId, params) {
  if (!initialized) {
    throw new AdapterError("PROTOCOL_ERROR", "invoke before initialize");
  }
  if (!isPlainObject(params)) {
    throw new AdapterError("PROTOCOL_ERROR", "invoke params must be an object");
  }
  if (params.protocol_version !== PROTOCOL_VERSION) {
    throw new AdapterError("PROTOCOL_ERROR", "unsupported protocol_version");
  }
  if (params.verb !== "git_status") {
    if (typeof params.verb === "string") {
      throw new AdapterError("UNKNOWN_VERB", "unknown verb: " + params.verb);
    }
    throw new AdapterError("PROTOCOL_ERROR", "invoke verb must be a string");
  }
  const path = validateArgs(params.args);
  const result = await hostExec(["git", "status", "--porcelain", "-b"], path);
  const receipt = result.receipt;
  if (
    !isPlainObject(receipt) ||
    typeof receipt.returncode !== "number" ||
    !Number.isInteger(receipt.returncode) ||
    typeof receipt.stdout !== "string" ||
    typeof receipt.stderr !== "string"
  ) {
    throw new AdapterError("ADAPTER_ERROR", "malformed host/exec receipt");
  }
  if (cancelledIds.has(requestId)) {
    cancelledIds.delete(requestId);
    throw new AdapterError("CANCELLED", "invoke cancelled");
  }
  const payload = {
    available: receipt.returncode === 0,
    path,
    status: receipt.stdout,
  };
  if (receipt.returncode !== 0) {
    payload.error = receipt.stderr.length > 0 ? receipt.stderr : "git status failed";
  }
  return { payload };
}

async function handleRequest(message) {
  const requestId = message.id;
  if (message.jsonrpc !== "2.0") {
    sendError(requestId, -32600, "PROTOCOL_ERROR", "jsonrpc must be 2.0");
    return;
  }
  if (typeof requestId !== "number" || !Number.isInteger(requestId) || requestId < 0) {
    sendError(requestId, -32600, "PROTOCOL_ERROR", "invalid request id");
    return;
  }
  const method = message.method;
  const params = Object.prototype.hasOwnProperty.call(message, "params") ? message.params : {};
  try {
    let result;
    if (method === "manifest") {
      result = manifest();
    } else if (method === "initialize") {
      result = initialize(params);
    } else if (method === "invoke") {
      result = await invoke(requestId, params);
    } else if (method === "health") {
      result = { ok: true, adapter_id: ADAPTER_ID };
    } else if (method === "shutdown") {
      result = { ok: true };
      shutdownRequested = true;
    } else {
      throw new AdapterError("UNKNOWN_METHOD", "unknown method: " + String(method), -32601);
    }
    if (method === "shutdown") {
      const line = canonicalStringify({ jsonrpc: "2.0", id: requestId, result }) + "\n";
      process.stdout.write(line, () => {
        process.exit(0);
      });
      return;
    }
    sendResult(requestId, result);
  } catch (err) {
    if (err instanceof AdapterError) {
      sendError(requestId, err.rpcCode, err.code, err.message);
    } else {
      const text = err && err.message ? err.message : String(err);
      sendError(requestId, -32603, "ADAPTER_ERROR", "internal error: " + text);
    }
  }
}

function handleLine(line) {
  if (line.trim() === "") return;
  if (Buffer.byteLength(line, "utf8") > MAX_LINE_BYTES) {
    sendError(null, -32700, "PROTOCOL_ERROR", "input line exceeds 8388608 bytes");
    return;
  }
  let message;
  try {
    message = JSON.parse(line);
  } catch (err) {
    sendError(null, -32700, "PROTOCOL_ERROR", "parse error: " + String(err && err.message ? err.message : err));
    return;
  }
  if (!isPlainObject(message)) {
    sendError(null, -32600, "PROTOCOL_ERROR", "invalid request");
    return;
  }
  if ("method" in message) {
    if (typeof message.method !== "string") {
      if ("id" in message) {
        sendError(message.id, -32600, "PROTOCOL_ERROR", "invalid method");
      }
      return;
    }
    if (!("id" in message)) {
      if (message.method === "cancel" && isPlainObject(message.params)) {
        const target = message.params.id;
        if (typeof target === "number" && Number.isInteger(target)) {
          cancelledIds.add(target);
        }
      }
      return;
    }
    if (shutdownRequested) return;
    handleRequest(message).catch((err) => {
      const text = err && err.message ? err.message : String(err);
      process.stderr.write("node-gitops internal error: " + text + "\n");
    });
    return;
  }
  if ("id" in message) {
    const id = message.id;
    if (typeof id === "string" && callbackWaiters.has(id)) {
      const resolve = callbackWaiters.get(id);
      callbackWaiters.delete(id);
      resolve(message);
    } else {
      process.stderr.write("node-gitops ignored response with unknown id\n");
    }
    return;
  }
  if ("error" in message || "result" in message) return;
  sendError(message.id, -32600, "PROTOCOL_ERROR", "invalid request");
}

const rl = readline.createInterface({
  input: process.stdin,
  crlfDelay: Infinity,
  terminal: false,
});

rl.on("line", handleLine);
rl.on("close", () => {
  if (!shutdownRequested) {
    process.exit(0);
  }
});
