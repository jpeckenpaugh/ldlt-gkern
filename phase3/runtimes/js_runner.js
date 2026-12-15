'use strict';

// GKH Phase 3 JavaScript code-mode runner (`gkh-code-mode-rpc/1.0`).
//
// Launched only as:
//   node --permission --allow-fs-read=<runtimes_dir> <runtimes_dir>/js_runner.js
//
// Model code runs in a fresh `vm` context per execute with only `k`, `console`
// and ECMAScript built-ins. `node:vm` is NOT a security boundary; the Node
// permission model (no fs write/child/worker/net allowances) is the process
// capability backstop. All kernel effects are host-brokered `k.call` RPCs.

const fs = require('node:fs');
const vm = require('node:vm');

const PROTOCOL_VERSION = 'gkh-code-mode-rpc/1.0';
const DEFAULT_MAX_FRAME_BYTES = 1048576;
const ERROR_MESSAGE_MAX_BYTES = 4096;

let maxFrameBytes = DEFAULT_MAX_FRAME_BYTES;
let maxSourceBytes = 65536;
let initialized = false;
let lastHostRequestId = 0;
let nextRunnerRequestId = 1;
let activeExecute = null;
let inputText = '';
let fatalInput = false;

const JS_WRAPPER_PREFIX = '(async () => {\n"use strict";\n';
const JS_WRAPPER_SUFFIX = '\n})()';

const BOOTSTRAP_SOURCE = String.raw`(function () {
  "use strict";
  const hostCall = globalThis.__gkhCall;
  const hostConsole = globalThis.__gkhConsole;
  delete globalThis.__gkhCall;
  delete globalThis.__gkhConsole;

  class KernelCallError extends Error {
    constructor(cls, code, message) {
      super(String(cls) + ": " + String(message));
      this.name = "KernelCallError";
      this.class = cls;
      this.code = code;
    }
  }

  let nextCallId = 1;

  function pyTruthy(value) {
    if (value === null || value === undefined) return false;
    if (typeof value === "boolean") return value;
    if (typeof value === "number") return value !== 0;
    if (typeof value === "string") return value.length > 0;
    if (Array.isArray(value)) return value.length > 0;
    if (typeof value === "object") return Object.keys(value).length > 0;
    return true;
  }

  function formatArg(value) {
    if (typeof value === "string") return value;
    if (value instanceof Error) {
      const name = value.name ? String(value.name) : "Error";
      const message = value.message ? String(value.message) : "";
      return name + ": " + message;
    }
    if (value === null || typeof value === "object" || typeof value === "function") {
      try {
        const text = JSON.stringify(value);
        if (typeof text === "string") return text;
      } catch (e) {}
      return String(value);
    }
    return String(value);
  }

  function emitConsole(stream, args) {
    let text = "";
    for (let i = 0; i < args.length; i++) {
      if (i > 0) text += " ";
      text += formatArg(args[i]);
    }
    text += "\n";
    hostConsole(stream, text);
  }

  const consoleView = {
    log(...args) { emitConsole("stdout", args); },
    info(...args) { emitConsole("stdout", args); },
    debug(...args) { emitConsole("stdout", args); },
    warn(...args) { emitConsole("stderr", args); },
    error(...args) { emitConsole("stderr", args); },
  };

  function callVerb(verb, args) {
    const callId = nextCallId++;
    let argsJson;
    try {
      const value = args === undefined ? {} : args;
      argsJson = JSON.stringify(value);
      if (typeof argsJson !== "string") {
        throw new TypeError("arguments are not JSON-serializable");
      }
    } catch (e) {
      return Promise.reject(e);
    }
    return new Promise((resolve, reject) => {
      const onResult = (payloadJson) => {
        let payload;
        try {
          payload = JSON.parse(payloadJson);
        } catch (e) {
          reject(new Error("invalid host response"));
          return;
        }
        if (payload && payload.error) {
          const cls = String(payload.error.class || "HostError");
          const code = Number(payload.error.code);
          const message = String(payload.error.message || "");
          reject(new KernelCallError(cls, code, message));
          return;
        }
        const response = payload && payload.response;
        if (!response || typeof response !== "object") {
          reject(new Error("invalid host response"));
          return;
        }
        const provenance = response.provenance;
        const receipts = (provenance && provenance.commands) || [];
        resolve({
          ok: !pyTruthy(response.payload && response.payload.error),
          verb: response.verb,
          payload: response.payload,
          receipts: receipts,
          token_estimate: response.token_estimate,
          estimate_method: response.estimate_method,
          budget: response.budget,
          truncated: response.truncated,
          provenance: provenance,
        });
      };
      try {
        hostCall(callId, String(verb), argsJson, onResult);
      } catch (e) {
        reject(new Error("host call failed"));
      }
    });
  }

  function mergeArgs(base, opts) {
    const merged = {};
    if (opts !== null && opts !== undefined) {
      if (typeof opts !== "object" || Array.isArray(opts)) {
        throw new TypeError("opts must be an object");
      }
      for (const key of Object.keys(opts)) merged[key] = opts[key];
    }
    for (const key of Object.keys(base)) merged[key] = base[key];
    return merged;
  }

  const k = {
    call(verb, args) {
      return callVerb(verb, args === undefined ? {} : args);
    },
    read(path, opts) {
      return callVerb("read", mergeArgs({path: path}, opts));
    },
    write(path, content, opts) {
      return callVerb("write", mergeArgs({path: path, content: content}, opts));
    },
    patch(path, target, replacement, opts) {
      return callVerb("patch", mergeArgs({path: path, target: target, replacement: replacement}, opts));
    },
    edit(path, opts) {
      return callVerb("edit", mergeArgs({path: path}, opts));
    },
    exec(cmd, opts) {
      return callVerb("exec", mergeArgs({cmd: cmd}, opts));
    },
    search(pattern, opts) {
      return callVerb("search", mergeArgs({pattern: pattern}, opts));
    },
    status(opts) {
      return callVerb("status", mergeArgs({}, opts));
    },
    audit_deliverables(path, opts) {
      return callVerb("audit_deliverables", mergeArgs({path: path}, opts));
    },
  };

  globalThis.k = k;
  globalThis.console = consoleView;
})();`;

const BOOTSTRAP_SCRIPT = new vm.Script(BOOTSTRAP_SOURCE, {
  filename: '<gkh-bootstrap>',
});

function writeAllSync(text) {
  const buffer = Buffer.from(text, 'utf8');
  let offset = 0;
  while (offset < buffer.length) {
    const written = fs.writeSync(1, buffer, offset, buffer.length - offset);
    if (!Number.isInteger(written) || written <= 0) {
      throw new Error('short write to stdout');
    }
    offset += written;
  }
}

function writeFrame(value) {
  const line = JSON.stringify(value);
  writeAllSync(line + '\n');
}

function writeRawLine(line) {
  writeAllSync(line + '\n');
}

function protocolError(id, code, message) {
  writeFrame({
    jsonrpc: '2.0',
    id,
    error: {
      code,
      message,
      data: {class: 'ProtocolError'},
    },
  });
}

function reportFrameProblem(message, fatal) {
  const id = lastHostRequestId >= 1 ? lastHostRequestId : 1;
  try {
    protocolError(id, -32006, message);
  } catch (e) {
    process.exit(1);
  }
  if (fatal) {
    process.exit(1);
  }
}

function truncateUtf8(text, maxBytes) {
  const buffer = Buffer.from(String(text), 'utf8');
  if (buffer.length <= maxBytes) return buffer.toString('utf8');
  let end = maxBytes;
  while (end > 0 && (buffer[end] & 0xc0) === 0x80) end -= 1;
  return buffer.subarray(0, end).toString('utf8');
}

function describeError(error) {
  let cls = 'Error';
  let message = '';
  if (error !== null && typeof error === 'object') {
    if (typeof error.name === 'string' && error.name.length > 0) {
      cls = error.name;
    }
    if (typeof error.message === 'string') {
      message = error.message;
    } else {
      message = String(error);
    }
  } else {
    message = String(error);
  }
  return {
    class: truncateUtf8(cls, ERROR_MESSAGE_MAX_BYTES),
    message: truncateUtf8(message, ERROR_MESSAGE_MAX_BYTES),
  };
}

function permissionModelActive() {
  if (!process.permission || typeof process.permission.has !== 'function') {
    return false;
  }
  try {
    return (
      process.permission.has('fs.write') === false &&
      process.permission.has('child-process') === false &&
      process.permission.has('worker') === false &&
      process.permission.has('fs.read', '/etc/passwd') === false
    );
  } catch (e) {
    return false;
  }
}

function isPlainObject(value) {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}

function handleInitialize(request) {
  const params = request.params;
  if (!isPlainObject(params)) {
    protocolError(request.id, -32602, 'initialize params must be an object');
    return;
  }
  if (params.protocol_version !== PROTOCOL_VERSION) {
    protocolError(request.id, -32602, 'initialize protocol_version mismatch');
    return;
  }
  if (params.language !== 'javascript') {
    protocolError(request.id, -32602, 'initialize language must be javascript');
    return;
  }
  const limits = params.limits;
  if (!isPlainObject(limits)) {
    protocolError(request.id, -32602, 'initialize limits must be an object');
    return;
  }
  const frameLimit = limits.max_frame_bytes;
  if (!Number.isInteger(frameLimit) || frameLimit < 1) {
    protocolError(request.id, -32602, 'initialize limits.max_frame_bytes must be a positive integer');
    return;
  }
  if (Number.isInteger(limits.max_source_bytes) && limits.max_source_bytes >= 1) {
    maxSourceBytes = limits.max_source_bytes;
  }
  maxFrameBytes = frameLimit;
  initialized = true;
  writeFrame({
    jsonrpc: '2.0',
    id: request.id,
    result: {
      protocol_version: PROTOCOL_VERSION,
      language: 'javascript',
      runtime_version: process.version,
      permission_model: permissionModelActive(),
      capabilities: ['k.call', 'k.console'],
    },
  });
}

function makeHostBridge(active) {
  return {
    call(callId, verb, argsJson, onResult) {
      if (activeExecute !== active || active.finished) {
        return;
      }
      if (!Number.isInteger(callId) || callId < 1 || typeof verb !== 'string' || typeof argsJson !== 'string') {
        try {
          onResult(JSON.stringify({
            error: {code: -32003, message: 'invalid k.call bridge arguments', class: 'InvalidArguments'},
          }));
        } catch (e) {}
        return;
      }
      const requestId = nextRunnerRequestId++;
      active.pending.set(requestId, onResult);
      const frame =
        '{"jsonrpc":"2.0","id":' +
        requestId +
        ',"method":"k.call","params":{"execute_id":' +
        active.executeId +
        ',"call_id":' +
        callId +
        ',"verb":' +
        JSON.stringify(verb) +
        ',"args":' +
        argsJson +
        '}}';
      try {
        writeRawLine(frame);
      } catch (e) {
        active.pending.delete(requestId);
      }
    },
    console(stream, text) {
      if (activeExecute !== active || active.finished) return;
      if (stream !== 'stdout' && stream !== 'stderr') return;
      if (typeof text !== 'string') text = String(text);
      writeFrame({
        jsonrpc: '2.0',
        method: 'k.console',
        params: {
          execute_id: active.executeId,
          stream,
          text,
        },
      });
    },
  };
}

async function runExecute(active, source) {
  const wrapped = JS_WRAPPER_PREFIX + source + JS_WRAPPER_SUFFIX;
  let script;
  try {
    script = new vm.Script(wrapped, {filename: '<model>'});
  } catch (error) {
    return {status: 'error', error: describeError(error)};
  }

  const hostBridge = makeHostBridge(active);
  const sandbox = Object.create(null);
  sandbox.__gkhCall = hostBridge.call;
  sandbox.__gkhConsole = hostBridge.console;
  let context;
  try {
    context = vm.createContext(sandbox, {
      codeGeneration: {strings: false, wasm: false},
    });
    BOOTSTRAP_SCRIPT.runInContext(context);
  } catch (error) {
    return {status: 'error', error: describeError(error)};
  }

  try {
    const promise = script.runInContext(context);
    await promise;
    // Give the host realm one macrotask to observe unhandled rejections from
    // fire-and-forget promises (notably vm's rejected dynamic-import promise).
    await new Promise((resolve) => setImmediate(resolve));
    if (active.unhandledRejection) {
      return {status: 'error', error: describeError(active.unhandledRejection)};
    }
    return {status: 'ok', error: null};
  } catch (error) {
    return {status: 'error', error: describeError(error)};
  }
}

process.on('unhandledRejection', (reason) => {
  if (activeExecute !== null && !activeExecute.finished) {
    activeExecute.unhandledRejection = reason;
  }
});

function handleExecute(request) {
  if (!initialized) {
    protocolError(request.id, -32006, 'execute before initialize');
    return;
  }
  if (activeExecute !== null) {
    protocolError(request.id, -32006, 'execute already in flight');
    return;
  }
  const params = request.params;
  if (!isPlainObject(params)) {
    protocolError(request.id, -32602, 'execute params must be an object');
    return;
  }
  if (!Number.isInteger(params.execute_id) || params.execute_id < 1) {
    protocolError(request.id, -32602, 'execute_id must be a positive integer');
    return;
  }
  if (typeof params.source !== 'string') {
    protocolError(request.id, -32602, 'execute source must be a string');
    return;
  }
  if (Buffer.byteLength(params.source, 'utf8') > maxSourceBytes) {
    writeFrame({
      jsonrpc: '2.0',
      id: request.id,
      result: {
        status: 'error',
        error: {class: 'SourceTooLarge', message: 'source exceeds max_source_bytes'},
      },
    });
    return;
  }
  const active = {
    executeId: params.execute_id,
    requestId: request.id,
    pending: new Map(),
    finished: false,
  };
  activeExecute = active;
  runExecute(active, params.source).then((result) => {
    if (activeExecute !== active) return;
    active.finished = true;
    activeExecute = null;
    try {
      writeFrame({
        jsonrpc: '2.0',
        id: request.id,
        result,
      });
    } catch (e) {
      process.exit(1);
    }
  }, (error) => {
    if (activeExecute !== active) return;
    active.finished = true;
    activeExecute = null;
    try {
      writeFrame({
        jsonrpc: '2.0',
        id: request.id,
        result: {status: 'error', error: describeError(error)},
      });
    } catch (e) {
      process.exit(1);
    }
  });
}

function handleKCallResponse(response) {
  const active = activeExecute;
  if (!active || active.finished) return;
  const id = response.id;
  if (!Number.isInteger(id) || id < 1) return;
  const callback = active.pending.get(id);
  if (!callback) return;
  active.pending.delete(id);
  let payloadJson;
  if (Object.prototype.hasOwnProperty.call(response, 'error')) {
    const error = response.error;
    const cls = error && error.data && typeof error.data.class === 'string'
      ? error.data.class
      : 'HostError';
    payloadJson = JSON.stringify({
      error: {
        code: error && Number.isInteger(error.code) ? error.code : -32603,
        message: error && typeof error.message === 'string' ? error.message : 'host error',
        class: cls,
      },
    });
  } else if (response.result && typeof response.result === 'object' &&
             response.result.response && typeof response.result.response === 'object') {
    payloadJson = JSON.stringify({response: response.result.response});
  } else {
    payloadJson = JSON.stringify({
      error: {code: -32006, message: 'invalid k.call response', class: 'ProtocolError'},
    });
  }
  try {
    callback(payloadJson);
  } catch (e) {
    // A context callback throwing must not take down the runner.
  }
}

function handleRequest(message) {
  const method = message.method;
  if (method === 'initialize') {
    handleInitialize(message);
    return;
  }
  if (method === 'execute') {
    handleExecute(message);
    return;
  }
  if (method === 'shutdown') {
    writeFrame({jsonrpc: '2.0', id: message.id, result: {}});
    process.exit(0);
  }
  if (method === 'ping') {
    writeFrame({jsonrpc: '2.0', id: message.id, result: {}});
    return;
  }
  protocolError(message.id, -32601, 'unknown method ' + JSON.stringify(method));
}

function handleNotification(message) {
  if (message.method === 'cancel') {
    // Reserved/no-op: host SIGKILL is authoritative.
    return;
  }
  reportFrameProblem('unexpected notification method', false);
}

function handleMessage(message) {
  if (!isPlainObject(message)) {
    reportFrameProblem('protocol frame is not an object', false);
    return;
  }
  if (message.jsonrpc !== '2.0') {
    reportFrameProblem('unsupported jsonrpc version', false);
    return;
  }
  const hasId = Object.prototype.hasOwnProperty.call(message, 'id');
  if (hasId) {
    if (!Number.isInteger(message.id) || message.id < 1) {
      reportFrameProblem('JSON-RPC id must be a positive integer', false);
      return;
    }
    lastHostRequestId = message.id;
    if (typeof message.method === 'string') {
      handleRequest(message);
    } else {
      handleKCallResponse(message);
    }
    return;
  }
  if (typeof message.method === 'string') {
    handleNotification(message);
    return;
  }
  reportFrameProblem('protocol frame shape is invalid', false);
}

function handleLine(line) {
  if (line.length === 0) {
    reportFrameProblem('empty protocol frame', false);
    return;
  }
  let message;
  try {
    message = JSON.parse(line);
  } catch (e) {
    reportFrameProblem('invalid JSON protocol frame', false);
    return;
  }
  handleMessage(message);
}

function processInputChunk(chunk) {
  if (fatalInput) return;
  inputText += chunk;
  let index;
  while ((index = inputText.indexOf('\n')) >= 0) {
    const line = inputText.slice(0, index);
    inputText = inputText.slice(index + 1);
    if (Buffer.byteLength(line, 'utf8') + 1 > maxFrameBytes) {
      reportFrameProblem('host frame exceeds max_frame_bytes', false);
      continue;
    }
    handleLine(line);
  }
  if (Buffer.byteLength(inputText, 'utf8') + 1 > maxFrameBytes) {
    fatalInput = true;
    reportFrameProblem('host frame exceeds max_frame_bytes', true);
  }
}

process.stdin.setEncoding('utf8');
process.stdin.on('data', processInputChunk);
process.stdin.on('end', () => {
  if (!activeExecute) {
    process.exit(0);
  }
});
process.stdin.on('error', () => {
  process.exit(0);
});
