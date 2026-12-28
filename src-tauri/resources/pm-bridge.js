/* Personal Manager offline plugin bridge (PMSP 1.2 / Bridge 1.1).
 *
 * Served from http://pm-plugin.localhost/_host/pm-bridge.js with no external
 * dependencies. The script mounts window.pm synchronously, applies host-pushed
 * theme tokens to :root and exchanges RPC/action/stream events with the host
 * over the per-frame private MessagePort transferred by pm:host:init.
 */
(function () {
  'use strict';

  if (typeof window === 'undefined' || typeof document === 'undefined') return;
  if (window.pm) return;

  var HANDSHAKE_TIMEOUT_MS = 15000;
  var RPC_TIMEOUT_MS = 60000;
  var MAX_EARLY_ACTION_EVENTS = 64;
  var MAX_EARLY_STREAM_EVENTS = 64;

  function PmBridgeError(code, message, details) {
    if (!(this instanceof PmBridgeError)) {
      return new PmBridgeError(code, message, details);
    }
    var error = Error.call(this, message);
    this.name = 'PmBridgeError';
    this.code = typeof code === 'string' && code ? code : 'internal_error';
    this.message = typeof message === 'string' && message ? message : String(message || this.code);
    if (details !== undefined) this.details = details;
    if (error && error.stack) this.stack = error.stack;
    else if (Error.captureStackTrace) Error.captureStackTrace(this, PmBridgeError);
  }
  PmBridgeError.prototype = Object.create(Error.prototype);
  PmBridgeError.prototype.constructor = PmBridgeError;

  function isObject(value) {
    return typeof value === 'object' && value !== null && !Array.isArray(value);
  }

  function sliceArgs(args) {
    return Array.prototype.slice.call(args || []);
  }

  function toBridgeError(raw, fallbackCode) {
    if (raw instanceof PmBridgeError) return raw;
    var fallback = fallbackCode || 'internal_error';
    if (isObject(raw)) {
      var code = typeof raw.code === 'string' && raw.code ? raw.code : fallback;
      var message = typeof raw.message === 'string' && raw.message ? raw.message : code;
      var details = raw.details !== undefined ? raw.details : raw.data;
      return new PmBridgeError(code, message, details);
    }
    if (typeof raw === 'string' && raw) return new PmBridgeError(fallback, raw);
    if (raw === null || raw === undefined) {
      return new PmBridgeError(fallback, 'bridge request failed');
    }
    return new PmBridgeError(fallback, String(raw));
  }

  var port = null;
  var ready = false;
  var rpcSequence = 0;
  var queuedRpc = [];
  var inFlightRpc = Object.create(null);
  var actionRuns = Object.create(null);
  var earlyActionEvents = Object.create(null);
  var earlyActionKeys = [];
  var streams = Object.create(null);
  var earlyStreamEvents = Object.create(null);
  var earlyStreamKeys = [];
  var watchers = Object.create(null);
  var themeListeners = [];
  var currentTheme = null;
  var themeInitialized = false;
  var appliedTokens = Object.create(null);
  var handshakeTimer = null;

  function safeParentPost(message) {
    try {
      if (window.parent && typeof window.parent.postMessage === 'function') {
        window.parent.postMessage(message, '*');
      }
    } catch (_error) {
      // Ignore a closed host window; the handshake timer reports timeout.
    }
  }

  function startHandshakeTimer() {
    if (handshakeTimer !== null) return;
    handshakeTimer = setTimeout(function () {
      handshakeTimer = null;
      if (ready) return;
      var queued = queuedRpc;
      queuedRpc = [];
      for (var i = 0; i < queued.length; i += 1) {
        var entry = queued[i];
        if (entry.timer !== null) clearTimeout(entry.timer);
        entry.reject(new PmBridgeError('timeout', 'pm bridge handshake timed out'));
      }
    }, HANDSHAKE_TIMEOUT_MS);
  }

  function stopHandshakeTimer() {
    if (handshakeTimer !== null) {
      clearTimeout(handshakeTimer);
      handshakeTimer = null;
    }
  }

  function onWindowMessage(event) {
    if (!event || event.source !== window.parent) return;
    var data = event.data;
    if (!isObject(data) || data.type !== 'pm:host:init') return;
    if (port) return;
    var incoming = event.ports && event.ports[0];
    if (!incoming) return;
    port = incoming;
    try {
      window.removeEventListener('message', onWindowMessage);
    } catch (_error) {
      // Non-fatal: port binding below still proceeds.
    }
    port.onmessage = function (portEvent) {
      onPortMessage(portEvent ? portEvent.data : null);
    };
    port.onmessageerror = function () {
      failAllPending(new PmBridgeError('cancelled', 'pm bridge message channel failed'));
    };
    if (typeof port.start === 'function') {
      try {
        port.start();
      } catch (_error) {
        // Ignore: browsers may auto-start ports on onmessage assignment.
      }
    }
    safeParentPost({ type: 'pm:ready' });
  }

  function failAllPending(error) {
    var id;
    for (id in inFlightRpc) {
      if (!Object.prototype.hasOwnProperty.call(inFlightRpc, id)) continue;
      var pending = inFlightRpc[id];
      delete inFlightRpc[id];
      if (pending.timer !== null) clearTimeout(pending.timer);
      pending.reject(error);
    }
    var queued = queuedRpc;
    queuedRpc = [];
    for (var i = 0; i < queued.length; i += 1) {
      var entry = queued[i];
      if (entry.timer !== null) clearTimeout(entry.timer);
      entry.reject(error);
    }
  }

  function onPortMessage(message) {
    if (!isObject(message)) return;
    switch (message.type) {
      case 'pm:theme':
        applyTheme(message.theme);
        break;
      case 'pm:ready':
        markReady();
        break;
      case 'pm:rpc:result':
        handleRpcResult(message);
        break;
      case 'pm:action.done':
        handleActionDone(message);
        break;
      case 'pm:action.error':
        handleActionError(message);
        break;
      case 'pm:ai.stream.chunk':
        handleStreamChunk(message);
        break;
      case 'pm:ai.stream.done':
        handleStreamDone(message);
        break;
      case 'pm:ai.stream.error':
        handleStreamError(message);
        break;
      case 'pm:execution.frame':
      case 'pm:capability.frame':
      case 'pm:watch.frame':
        handleExecutionFrame(message);
        break;
      default:
        break;
    }
  }

  function setRootAttribute(name, value) {
    if (typeof value !== 'string' || !value) return;
    try {
      document.documentElement.setAttribute(name, value);
    } catch (_error) {
      // Attribute writes must never break bridge RPC.
    }
  }

  function isSafeTokenName(name) {
    return typeof name === 'string' && /^--[a-z0-9-]+$/i.test(name);
  }

  function isSafeTokenValue(value) {
    return typeof value === 'string' &&
      value.length > 0 &&
      !/url\s*\(|@import|[;{}<>\\]/i.test(value);
  }

  function applyTokenMap(tokens) {
    var root = document.documentElement;
    var next = Object.create(null);
    var key;
    if (isObject(tokens)) {
      for (key in tokens) {
        if (!Object.prototype.hasOwnProperty.call(tokens, key)) continue;
        if (!isSafeTokenName(key) || !isSafeTokenValue(tokens[key])) continue;
        next[key] = tokens[key];
      }
    }
    // Derive documented status aliases when the host did not include them.
    if (!next['--status-attention'] && next['--status-warning']) {
      next['--status-attention'] = next['--status-warning'];
    }
    if (!next['--status-attention-text'] && next['--status-warning-text']) {
      next['--status-attention-text'] = next['--status-warning-text'];
    }
    if (!next['--status-attention-soft'] && next['--status-warning-soft']) {
      next['--status-attention-soft'] = next['--status-warning-soft'];
    }
    if (!next['--status-idle'] && next['--status-unavailable']) {
      next['--status-idle'] = next['--status-unavailable'];
    }
    if (!next['--status-idle-text'] && next['--status-unavailable-text']) {
      next['--status-idle-text'] = next['--status-unavailable-text'];
    }
    if (!next['--status-idle-soft'] && next['--status-unavailable-soft']) {
      next['--status-idle-soft'] = next['--status-unavailable-soft'];
    }
    for (key in appliedTokens) {
      if (Object.prototype.hasOwnProperty.call(appliedTokens, key) && !next[key]) {
        try {
          root.style.removeProperty(key);
        } catch (_error) {
          // Ignore unsupported style mutations.
        }
      }
    }
    for (key in next) {
      if (!Object.prototype.hasOwnProperty.call(next, key)) continue;
      try {
        root.style.setProperty(key, next[key]);
      } catch (_error) {
        // Ignore unsupported style mutations.
      }
    }
    appliedTokens = next;
  }

  function themeState(theme) {
    return {
      themeId: typeof theme.themeId === 'string' ? theme.themeId : '',
      baseTheme: typeof theme.baseTheme === 'string' ? theme.baseTheme : '',
      appearance: typeof theme.appearance === 'string' ? theme.appearance : '',
      density: typeof theme.density === 'string' ? theme.density : '',
    };
  }

  function sameTheme(left, right) {
    return !!left && !!right &&
      left.themeId === right.themeId &&
      left.baseTheme === right.baseTheme &&
      left.appearance === right.appearance &&
      left.density === right.density;
  }

  function applyTheme(theme) {
    if (!isObject(theme)) return;
    var root = document.documentElement;
    setRootAttribute('data-theme', theme.baseTheme);
    setRootAttribute('data-theme-id', theme.themeId);
    setRootAttribute('data-appearance', theme.appearance);
    setRootAttribute('data-density', theme.density);
    setRootAttribute('data-sidebar-indicator', theme.sidebarIndicator);
    setRootAttribute('data-focus-style', theme.focusStyle);
    applyTokenMap(theme.tokens);

    var state = themeState(theme);
    var previous = currentTheme;
    currentTheme = state;
    if (!themeInitialized) {
      themeInitialized = true;
      return;
    }
    if (sameTheme(previous, state)) return;
    var listeners = themeListeners.slice();
    for (var i = 0; i < listeners.length; i += 1) {
      try {
        listeners[i]({
          themeId: state.themeId,
          baseTheme: state.baseTheme,
          appearance: state.appearance,
          density: state.density,
        });
      } catch (_error) {
        // A plugin callback must not break host theme delivery.
      }
    }
  }

  function markReady() {
    if (ready) return;
    ready = true;
    stopHandshakeTimer();
    var queued = queuedRpc;
    queuedRpc = [];
    for (var i = 0; i < queued.length; i += 1) {
      var entry = queued[i];
      if (entry.timer !== null) clearTimeout(entry.timer);
      sendRpc(entry);
    }
  }

  function sendRpc(entry) {
    if (!port) {
      entry.reject(new PmBridgeError('cancelled', 'pm bridge port is not available'));
      return;
    }
    var id = 'pmrpc-' + (++rpcSequence);
    entry.id = id;
    inFlightRpc[id] = entry;
    if (entry.deadline <= Date.now()) {
      delete inFlightRpc[id];
      entry.reject(new PmBridgeError('timeout', 'pm bridge RPC timed out'));
      return;
    }
    entry.timer = setTimeout(function () {
      if (!inFlightRpc[id]) return;
      delete inFlightRpc[id];
      entry.reject(new PmBridgeError('timeout', 'pm bridge RPC timed out'));
    }, RPC_TIMEOUT_MS);
    try {
      port.postMessage({
        type: 'pm:rpc',
        id: id,
        method: entry.method,
        args: entry.args,
      });
    } catch (cause) {
      if (inFlightRpc[id]) delete inFlightRpc[id];
      if (entry.timer !== null) clearTimeout(entry.timer);
      entry.reject(new PmBridgeError('cancelled', 'pm bridge port is closed'));
    }
  }

  function rpc(method, args) {
    return new Promise(function (resolve, reject) {
      var entry = {
        method: method,
        args: args || [],
        resolve: resolve,
        reject: reject,
        id: null,
        timer: null,
        deadline: Date.now() + (ready ? RPC_TIMEOUT_MS : HANDSHAKE_TIMEOUT_MS),
      };
      if (ready && port) {
        sendRpc(entry);
        return;
      }
      queuedRpc.push(entry);
      startHandshakeTimer();
    });
  }

  function handleRpcResult(message) {
    var id = typeof message.id === 'string' ? message.id : '';
    var entry = inFlightRpc[id];
    if (!entry) return;
    delete inFlightRpc[id];
    if (entry.timer !== null) clearTimeout(entry.timer);
    if (message.error !== undefined) {
      entry.reject(toBridgeError(message.error, 'internal_error'));
    } else {
      entry.resolve(message.result === undefined ? null : message.result);
    }
  }

  function rememberEarly(map, keys, key, value) {
    if (keys.length >= MAX_EARLY_ACTION_EVENTS && !map[key]) {
      var oldest = keys.shift();
      if (oldest !== undefined) delete map[oldest];
    }
    if (!map[key]) keys.push(key);
    map[key] = value;
  }

  function handleActionDone(message) {
    var runId = typeof message.runId === 'string' ? message.runId : '';
    if (!runId) return;
    var entry = actionRuns[runId];
    if (!entry) {
      rememberEarly(earlyActionEvents, earlyActionKeys, runId, {
        type: 'done',
        result: message.result,
      });
      return;
    }
    delete actionRuns[runId];
    entry.resolve(message.result === undefined ? null : message.result);
  }

  function handleActionError(message) {
    var runId = typeof message.runId === 'string' ? message.runId : '';
    if (!runId) return;
    var entry = actionRuns[runId];
    var error = toBridgeError(message.error, 'internal_error');
    if (!entry) {
      rememberEarly(earlyActionEvents, earlyActionKeys, runId, {
        type: 'error',
        error: error,
      });
      return;
    }
    delete actionRuns[runId];
    entry.reject(error);
  }

  function createActionHandle(runId) {
    var entry = {};
    var done = new Promise(function (resolve, reject) {
      entry.resolve = resolve;
      entry.reject = reject;
    });
    actionRuns[runId] = entry;
    var early = earlyActionEvents[runId];
    if (early) {
      delete earlyActionEvents[runId];
      var index = earlyActionKeys.indexOf(runId);
      if (index >= 0) earlyActionKeys.splice(index, 1);
      if (early.type === 'done') {
        delete actionRuns[runId];
        entry.resolve(early.result === undefined ? null : early.result);
      } else {
        delete actionRuns[runId];
        entry.reject(early.error);
      }
    }
    return { runId: runId, done: done };
  }

  function actionStart(actionId, payload) {
    var body = payload === undefined ? {} : payload;
    return rpc('action.start', [actionId, body]).then(function (result) {
      var runId = isObject(result) && typeof result.runId === 'string' ? result.runId : '';
      if (!runId) {
        throw new PmBridgeError('internal_error', 'action.start did not return a runId');
      }
      return createActionHandle(runId);
    });
  }

  function actionInvoke(actionId, payload) {
    return actionStart(actionId, payload).then(function (handle) {
      return handle.done;
    });
  }

  function actionCancel(runId) {
    return rpc('action.cancel', [runId]).then(function () {
      return undefined;
    });
  }

  function handleStreamEvent(type, message) {
    var streamId = typeof message.streamId === 'string' ? message.streamId : '';
    if (!streamId) return;
    var entry = streams[streamId];
    if (!entry) {
      rememberEarly(earlyStreamEvents, earlyStreamKeys, streamId + ':' + type, {
        type: type,
        message: message,
      });
      return;
    }
    if (type === 'chunk') {
      var delta = typeof message.delta === 'string' ? message.delta : '';
      entry.content += delta;
      var chunk = {
        streamId: streamId,
        delta: delta,
        finishReason: message.finishReason === undefined ? null : message.finishReason,
      };
      try {
        entry.onChunk(chunk);
      } catch (_error) {
        // Plugin callbacks must not break stream delivery.
      }
      return;
    }
    delete streams[streamId];
    if (type === 'done') {
      var response = isObject(message.response) ? message.response
        : (isObject(message.result) ? message.result : message);
      var normalized = {};
      var key;
      for (key in response) {
        if (Object.prototype.hasOwnProperty.call(response, key)) normalized[key] = response[key];
      }
      if (typeof normalized.content !== 'string') {
        normalized.content = typeof message.content === 'string' ? message.content : entry.content;
      }
      entry.resolve(normalized);
    } else {
      entry.reject(toBridgeError(message.error, 'internal_error'));
    }
  }

  function handleStreamChunk(message) {
    handleStreamEvent('chunk', message);
  }

  function handleStreamDone(message) {
    handleStreamEvent('done', message);
  }

  function handleStreamError(message) {
    handleStreamEvent('error', message);
  }

  function aiChatStream(request, onChunk) {
    return rpc('ai.chatStream', [request]).then(function (result) {
      var streamId = '';
      if (typeof result === 'string') streamId = result;
      else if (isObject(result) && typeof result.streamId === 'string') streamId = result.streamId;
      if (!streamId) {
        throw new PmBridgeError('internal_error', 'ai.chatStream did not return a streamId');
      }
      var entry = {
        onChunk: typeof onChunk === 'function' ? onChunk : function () {},
        content: typeof result.content === 'string' ? result.content : '',
      };
      var done = new Promise(function (resolve, reject) {
        entry.resolve = resolve;
        entry.reject = reject;
      });
      streams[streamId] = entry;
      var replayTypes = ['chunk', 'done', 'error'];
      for (var i = 0; i < replayTypes.length; i += 1) {
        var replayKey = streamId + ':' + replayTypes[i];
        var early = earlyStreamEvents[replayKey];
        if (!early) continue;
        delete earlyStreamEvents[replayKey];
        var earlyIndex = earlyStreamKeys.indexOf(replayKey);
        if (earlyIndex >= 0) earlyStreamKeys.splice(earlyIndex, 1);
        handleStreamEvent(early.type, early.message);
        if (!streams[streamId]) break;
      }
      return { streamId: streamId, done: done };
    });
  }

  function handleExecutionFrame(message) {
    var executionId = typeof message.executionId === 'string' ? message.executionId : '';
    var subscriptionId = typeof message.subscriptionId === 'string' ? message.subscriptionId : '';
    var frame = isObject(message.frame) ? message.frame : message;
    var keys = Object.keys(watchers);
    for (var i = 0; i < keys.length; i += 1) {
      var watcher = watchers[keys[i]];
      if (!watcher) continue;
      if (subscriptionId && watcher.subscriptionId && watcher.subscriptionId !== subscriptionId) continue;
      if (executionId && watcher.executionId !== executionId) continue;
      try {
        watcher.callback(frame);
      } catch (_error) {
        // Plugin callbacks must not break frame delivery.
      }
    }
  }

  function watchExecution(executionId, callback) {
    return rpc('capabilities.watchExecution', [executionId]).then(function (result) {
      var subscriptionId = '';
      if (typeof result === 'string') subscriptionId = result;
      else if (isObject(result) && typeof result.subscriptionId === 'string') {
        subscriptionId = result.subscriptionId;
      }
      var key = 'watch-' + (++rpcSequence);
      var active = true;
      watchers[key] = {
        executionId: executionId,
        subscriptionId: subscriptionId,
        callback: typeof callback === 'function' ? callback : function () {},
      };
      return function () {
        if (!active) return;
        active = false;
        delete watchers[key];
      };
    });
  }

  function rpcForward(method, args) {
    return rpc(method, args);
  }

  function voidRpcForward(method, args) {
    return rpc(method, args).then(function () {
      return undefined;
    });
  }

  function aiChatStreamShared(request, onChunk) {
    return aiChatStream(request, onChunk);
  }

  var theme = {
    onChange: function (callback) {
      if (typeof callback !== 'function') return function () {};
      themeListeners.push(callback);
      return function () {
        var index = themeListeners.indexOf(callback);
        if (index >= 0) themeListeners.splice(index, 1);
      };
    },
  };

  var capabilities = {
    list: function () {
      return rpcForward('capabilities.list', sliceArgs(arguments));
    },
    taskStatus: function () {
      return rpcForward('capabilities.taskStatus', sliceArgs(arguments));
    },
    runTask: function () {
      return rpcForward('capabilities.runTask', sliceArgs(arguments));
    },
    getRequest: function () {
      return rpcForward('capabilities.getRequest', sliceArgs(arguments));
    },
    cancelRequest: function () {
      return rpcForward('capabilities.cancelRequest', sliceArgs(arguments));
    },
    getExecution: function () {
      return rpcForward('capabilities.getExecution', sliceArgs(arguments));
    },
    watchExecution: function (executionId, callback) {
      return watchExecution(executionId, callback);
    },
    getExecutionResult: function () {
      return rpcForward('capabilities.getExecutionResult', sliceArgs(arguments));
    },
    getArtifacts: function () {
      return rpcForward('capabilities.getArtifacts', sliceArgs(arguments));
    },
    stopTask: function () {
      return voidRpcForward('capabilities.stopTask', sliceArgs(arguments));
    },
    serviceStatus: function () {
      return rpcForward('capabilities.serviceStatus', sliceArgs(arguments));
    },
    serviceDependency: function () {
      return rpcForward('capabilities.serviceDependency', sliceArgs(arguments));
    },
    startService: function () {
      return voidRpcForward('capabilities.startService', sliceArgs(arguments));
    },
    restartService: function () {
      return voidRpcForward('capabilities.restartService', sliceArgs(arguments));
    },
    stopService: function () {
      return voidRpcForward('capabilities.stopService', sliceArgs(arguments));
    },
  };

  var ai = {
    models: function () {
      return rpcForward('ai.models', sliceArgs(arguments));
    },
    chat: function () {
      return rpcForward('ai.chat', sliceArgs(arguments));
    },
    chatStream: function (request, onChunk) {
      return aiChatStreamShared(request, onChunk);
    },
    abortStream: function () {
      return voidRpcForward('ai.abortStream', sliceArgs(arguments));
    },
  };

  var storage = {
    get: function () {
      return rpcForward('storage.get', sliceArgs(arguments));
    },
    set: function () {
      return voidRpcForward('storage.set', sliceArgs(arguments));
    },
    delete: function () {
      return voidRpcForward('storage.delete', sliceArgs(arguments));
    },
    listKeys: function () {
      return rpcForward('storage.listKeys', sliceArgs(arguments));
    },
  };

  var media = {
    resolve: function () {
      return rpcForward('media.resolve', sliceArgs(arguments));
    },
    resolveArtifact: function () {
      return rpcForward('media.resolveArtifact', sliceArgs(arguments));
    },
  };

  var notify = {
    send: function () {
      return voidRpcForward('notify.send', sliceArgs(arguments));
    },
  };

  var host = {
    openExternalUrl: function () {
      return voidRpcForward('host.openExternalUrl', sliceArgs(arguments));
    },
    revealPath: function () {
      return voidRpcForward('host.revealPath', sliceArgs(arguments));
    },
  };

  window.pm = {
    context: {
      get: function () {
        return rpc('context.get', []);
      },
    },
    theme: theme,
    ui: {
      setHeight: function (height) {
        return voidRpcForward('ui.setHeight', [height]);
      },
    },
    action: {
      start: actionStart,
      invoke: actionInvoke,
      cancel: actionCancel,
    },
    storage: storage,
    media: media,
    ai: ai,
    capabilities: capabilities,
    notify: notify,
    host: host,
  };

  try {
    window.addEventListener('message', onWindowMessage);
  } catch (_error) {
    // No-op: host init cannot arrive without window messaging.
  }
  startHandshakeTimer();
})();
