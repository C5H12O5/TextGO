import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { test } from 'node:test';
import { setImmediate } from 'node:timers/promises';
import { createContext, runInContext } from 'node:vm';
import ts from 'typescript';

const require = createRequire(import.meta.url);
const { parse } = require('svelte/compiler');

const read = (path) => readFileSync(new URL(`../${path}`, import.meta.url), 'utf8');
// objects created inside a vm context have that context's prototypes, so compare plain copies
const plain = (value) => JSON.parse(JSON.stringify(value));
// let every queued promise continuation run
const flush = async () => {
  for (let i = 0; i < 3; i++) await setImmediate();
};

function deferred() {
  let resolve;
  let reject;
  const promise = new Promise((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

function transpile(source, module = ts.ModuleKind.None) {
  return ts.transpileModule(source, { compilerOptions: { target: ts.ScriptTarget.ES2022, module } }).outputText;
}

// TypeScript source of a component's instance script
function instanceScript(path) {
  const source = read(path);
  const { instance } = parse(source, { modern: true });
  return source.slice(instance.content.start, instance.content.end);
}

// Find production code by shape, so the tests run the real functions and listeners.
function extract(source, description, match) {
  const ast = ts.createSourceFile('source.ts', source, ts.ScriptTarget.Latest, true, ts.ScriptKind.TS);
  let found;
  const visit = (node) => {
    if (found) return;
    found = match(node, ast);
    if (!found) ts.forEachChild(node, visit);
  };
  visit(ast);
  assert.ok(found, `Missing production code: ${description}`);
  return found;
}

const functionNamed = (source, name) =>
  extract(source, `function ${name}`, (node, ast) =>
    ts.isFunctionDeclaration(node) && node.name?.text === name ? node.getText(ast).replace(/^export\s+/, '') : undefined
  );

const listenerFor = (source, event) =>
  extract(source, `${event} listener`, (node, ast) =>
    ts.isCallExpression(node) &&
    node.expression.getText(ast) === 'listen' &&
    ts.isStringLiteral(node.arguments[0]) &&
    node.arguments[0].text === event
      ? node.arguments[1].getText(ast)
      : undefined
  );

const guardCode = transpile(functionNamed(read('src/lib/executor.ts'), 'createExecutionGuard'));
const mouseShortcutCode = transpile(functionNamed(read('src/lib/helpers.ts'), 'isMouseShortcut'));
const constantsCode = transpile(read('src/lib/constants.ts'), ts.ModuleKind.CommonJS);
const shortcutCode = transpile(read('src/lib/shortcut.ts'), ts.ModuleKind.CommonJS);

function sharedStorage() {
  const storage = new Map();
  return {
    storage,
    localStorage: {
      getItem: (key) => storage.get(key) ?? null,
      setItem: (key, value) => storage.set(key, String(value))
    }
  };
}

// ---------------------------------------------------------------------------------------------
// Shortcut manager: the real shortcut.ts with native APIs, settings and matching replaced
// ---------------------------------------------------------------------------------------------

const OCR_SHORTCUT = 'Meta+Shift+KeyZ';
const KEYBOARD_SHORTCUT = 'Control+Shift+KeyT';

function managerFixture() {
  const calls = [];
  const emits = [];
  const errors = [];
  const executions = [];
  const listeners = new Map();
  const timers = [];
  const matchGates = [];
  const recognitions = new Map();
  const stores = {
    shortcuts: { current: {}, ready: Promise.resolve() },
    ocrAutoRecognize: { current: false, ready: Promise.resolve() },
    toolbarPositionOffsetX: { ready: Promise.resolve() },
    toolbarPositionOffsetY: { ready: Promise.resolve() }
  };
  const { localStorage } = sharedStorage();
  const context = createContext({
    console: { debug() {}, warn() {}, error: (...args) => errors.push(args) },
    crypto: { randomUUID },
    localStorage,
    setTimeout: (callback) => timers.push(callback)
  });
  context.window = context;
  const constants = {};
  runInContext(`(function(exports) { ${constantsCode}\n})`, context)(constants);
  const isMouseShortcut = runInContext(`${mouseShortcutCode}\nisMouseShortcut`, createContext({ ...constants }));
  const createExecutionGuard = runInContext(`${guardCode}\ncreateExecutionGuard`, context);

  // the next matcher call waits until the test releases it
  const nextMatchGate = () => {
    const gate = { started: deferred(), release: deferred() };
    matchGates.push(gate);
    return { started: gate.started.promise, release: () => gate.release.resolve() };
  };
  const match = async (rules) => {
    const gate = matchGates.shift();
    if (gate) {
      gate.started.resolve();
      await gate.release.promise;
    }
    return rules;
  };
  // one pending reading per capture and engine; the system engine is the one chosen in settings
  const readings = [];
  const recognition = (captureId, engine = 'system') => {
    const key = `${captureId}/${engine}`;
    if (!recognitions.has(key)) recognitions.set(key, deferred());
    return recognitions.get(key);
  };

  const modules = {
    '$lib/executor': { createExecutionGuard, execute: async (rule, selection) => executions.push({ rule, selection }) },
    '$lib/stores.svelte': stores,
    '$lib/matcher': {
      matchAll: async (text, rules) => match(rules),
      matchOne: async (text, rules) => (await match(rules))[0] ?? null
    },
    '$lib/ocr': {
      selectedOcrEngine: async () => 'system',
      recognizeCapture: (captureId, engine) => {
        readings.push([captureId, engine]);
        return recognition(captureId, engine).promise;
      }
    },
    '@tauri-apps/api/core': { invoke: async (command, args) => calls.push({ command, args: plain(args) }) },
    '@tauri-apps/api/event': {
      listen: async (event, handler) => listeners.set(event, handler),
      emitTo: async (target, event, payload) => emits.push([target, event, plain(payload)])
    },
    '@tauri-apps/api/window': { getCurrentWindow: () => ({ label: 'main' }) },
    './constants': constants,
    './helpers': { isMouseShortcut }
  };
  const load = (id) => {
    assert.ok(id in modules, `Unexpected import: ${id}`);
    return modules[id];
  };
  runInContext(`(function(require, exports) { ${shortcutCode}\n})`, context, { filename: 'shortcut.ts' })(load, {});

  return {
    calls,
    emits,
    errors,
    executions,
    stores,
    constants,
    nextMatchGate,
    recognition,
    readings,
    // deliver a native event the way Tauri calls a registered listener
    emit: (event, payload) => listeners.get(event)?.({ event, payload }),
    runTimers: async () => {
      while (timers.length) await timers.shift()();
    },
    toolbars: () =>
      calls
        .filter(({ command }) => command === 'show_toolbar')
        .map(({ args }) => {
          const payload = JSON.parse(args.payload);
          return payload.docked ? { capture: payload.capture.captureId } : { selection: payload.selection };
        })
  };
}

const ordinaryRule = (shortcut) => ({ id: 'ordinary', shortcut, case: '', action: 'snake_case' });

test('P1-3: an OCR gesture keeps an earlier keyboard match from taking the toolbar or sending output', async () => {
  for (const mode of ['toolbar', 'quiet']) {
    for (const ocrStage of ['none', 'selecting', 'pinned']) {
      const f = managerFixture();
      f.stores.shortcuts.current[KEYBOARD_SHORTCUT] = { mode, rules: [ordinaryRule(KEYBOARD_SHORTCUT)] };
      f.stores.shortcuts.current[OCR_SHORTCUT] = { mode: 'toolbar', rules: [], ocr: true };
      await flush();
      const gate = f.nextMatchGate();
      const ordinary = f.emit('shortcut', { shortcut: KEYBOARD_SHORTCUT, selection: 'old', appId: 'com.example' });
      await gate.started;
      // the native capture layer reports the OCR gesture first, then the pinned region
      if (ocrStage !== 'none') await f.emit('capture-started');
      if (ocrStage === 'pinned') await f.emit('ocr', { shortcut: OCR_SHORTCUT, appId: 'com.example', captureId: 1 });
      gate.release();
      await ordinary;
      await f.runTimers();

      const label = `${mode} mode, OCR ${ocrStage}`;
      if (ocrStage === 'none') {
        // control: without OCR the earlier match is still delivered
        assert.deepEqual(f.toolbars(), mode === 'toolbar' ? [{ selection: 'old' }] : [], label);
        assert.equal(f.executions.length, mode === 'quiet' ? 1 : 0, label);
      } else {
        assert.deepEqual(f.toolbars(), ocrStage === 'pinned' ? [{ capture: 1 }] : [], label);
        assert.equal(f.executions.length, 0, label);
      }
      assert.equal(f.errors.length, 0, label);
    }
  }
});

test('P1-3: an OCR gesture invalidates a pending automatic mouse selection', async () => {
  for (const ocr of [false, true]) {
    const f = managerFixture();
    const shortcut = f.constants.DBCLICK_SHORTCUT;
    f.stores.shortcuts.current[shortcut] = { mode: 'toolbar', rules: [ordinaryRule(shortcut)] };
    await flush();
    await f.emit('shortcut', { shortcut, captureId: 5, pending: true });
    if (ocr) await f.emit('capture-started');
    await f.emit('shortcut', { shortcut, selection: 'old', appId: 'com.example', captureId: 5 });
    await f.runTimers();
    assert.deepEqual(f.toolbars(), ocr ? [] : [{ selection: 'old' }], `OCR started: ${ocr}`);
    assert.equal(f.errors.length, 0);
  }
});

test('P2-1: a late failure or empty result for a replaced capture keeps the current result replayable', async () => {
  for (const outcome of ['error', 'empty']) {
    const f = managerFixture();
    const rules = [ordinaryRule(OCR_SHORTCUT)];
    f.stores.shortcuts.current[OCR_SHORTCUT] = { mode: 'toolbar', rules, ocr: true };
    f.stores.ocrAutoRecognize.current = true;
    await flush();

    // capture A is still being recognized when capture B replaces it
    const a = f.emit('ocr', { shortcut: OCR_SHORTCUT, appId: 'com.example', captureId: 1 });
    await flush();
    const b = f.emit('ocr', { shortcut: OCR_SHORTCUT, appId: 'com.example', captureId: 2 });
    await flush();
    const resultB = { text: 'text B', lines: [] };
    f.recognition(2).resolve(resultB);
    await b;

    // A finishes last
    f.emits.length = 0;
    if (outcome === 'error') f.recognition(1).reject(new Error('A failed'));
    else f.recognition(1).resolve({ text: ' ', lines: [] });
    await a;
    assert.deepEqual(f.emits, [], `${outcome}: nothing is sent for the replaced capture`);

    // a toolbar or pin that loads late still recovers B
    await f.emit('capture-status-request', { captureId: 2 });
    await f.emit('pin-ocr-request', { captureId: 2 });
    assert.deepEqual(
      f.emits,
      [
        ['toolbar', 'capture-ocr', { captureId: 2, status: 'done', rules: plain(rules), selection: 'text B' }],
        ['pin', 'pin-ocr', { captureId: 2, ...resultB }]
      ],
      outcome
    );

    // closing B's pin releases its text and rules
    f.emits.length = 0;
    await f.emit('pin-closed', { captureId: 2 });
    await f.emit('capture-status-request', { captureId: 2 });
    await f.emit('pin-ocr-request', { captureId: 2 });
    assert.deepEqual(f.emits, [], `${outcome}: nothing is replayed after the pin closes`);
  }
});

const actionRule = (shortcut, action) => ({ id: action, shortcut, case: '', action });
const SELECTION_ACTIONS = ['copy', 'cut', 'paste'];

test('OCR captures skip saved copy, cut and paste rules; keyboard selections keep them', async () => {
  const f = managerFixture();
  const actions = [...SELECTION_ACTIONS, 'snake_case'];
  f.stores.shortcuts.current[OCR_SHORTCUT] = {
    mode: 'toolbar',
    rules: actions.map((action) => actionRule(OCR_SHORTCUT, action)),
    ocr: true
  };
  f.stores.shortcuts.current[KEYBOARD_SHORTCUT] = {
    mode: 'toolbar',
    rules: actions.map((action) => actionRule(KEYBOARD_SHORTCUT, action))
  };
  f.stores.ocrAutoRecognize.current = true;
  await flush();

  const capture = f.emit('ocr', { shortcut: OCR_SHORTCUT, appId: 'com.example', captureId: 1 });
  await flush();
  f.recognition(1).resolve({ text: 'recognized', lines: [] });
  await capture;
  const done = f.emits.filter(
    ([target, event, payload]) => target === 'toolbar' && event === 'capture-ocr' && payload.rules
  );
  assert.deepEqual(
    done.map(([, , payload]) => payload.rules.map((rule) => rule.action)),
    [['snake_case']]
  );

  await f.emit('shortcut', { shortcut: KEYBOARD_SHORTCUT, selection: 'selected', appId: 'com.example' });
  await f.runTimers();
  const toolbar = f.calls.findLast(({ command }) => command === 'show_toolbar');
  assert.deepEqual(
    JSON.parse(toolbar.args.payload).rules.map((rule) => rule.action),
    actions
  );
});

const captureStatuses = (f) =>
  f.emits.filter(([target, event]) => target === 'toolbar' && event === 'capture-ocr').map(([, , payload]) => payload);
const pinPayloads = (f) =>
  f.emits.filter(([target, event]) => target === 'pin' && event === 'pin-ocr').map(([, , payload]) => payload);

test('an empty or failed reading offers the engine that has not read the capture yet', async () => {
  for (const outcome of ['empty', 'error']) {
    const f = managerFixture();
    f.stores.shortcuts.current[OCR_SHORTCUT] = { mode: 'toolbar', rules: [ordinaryRule(OCR_SHORTCUT)], ocr: true };
    f.stores.ocrAutoRecognize.current = true;
    await flush();

    const capture = f.emit('ocr', { shortcut: OCR_SHORTCUT, appId: 'com.example', captureId: 1 });
    await flush();
    if (outcome === 'empty') f.recognition(1).resolve({ text: ' ', lines: [] });
    else f.recognition(1).reject('system failed');
    await capture;
    assert.deepEqual(captureStatuses(f).at(-1).alternative, 'paddle_builtin', outcome);

    // the toolbar asks for it; once both engines have read the capture, none is offered
    const retry = f.emit('ocr-recognize', { captureId: 1, engine: 'paddle_builtin' });
    await flush();
    f.recognition(1, 'paddle_builtin').reject('built-in failed');
    await retry;
    assert.deepEqual(
      f.readings,
      [
        [1, 'system'],
        [1, 'paddle_builtin']
      ],
      outcome
    );
    assert.deepEqual(
      captureStatuses(f).at(-1),
      { captureId: 1, status: 'error', error: 'built-in failed', alternative: null },
      outcome
    );
    assert.equal(f.errors.filter(([message]) => !message.startsWith('Screenshot OCR failed')).length, 0);
  }
});

test('a Quick Mode failure offers the other engine in the toolbar it shows', async () => {
  const f = managerFixture();
  f.stores.shortcuts.current[OCR_SHORTCUT] = { mode: 'quiet', rules: [], ocr: true };
  await flush();
  const capture = f.emit('ocr', { shortcut: OCR_SHORTCUT, appId: 'com.example', captureId: 1 });
  await flush();
  f.recognition(1).reject('system failed');
  await capture;
  f.emits.length = 0;
  await f.emit('capture-status-request', { captureId: 1 });
  assert.deepEqual(captureStatuses(f), [
    { captureId: 1, status: 'error', error: 'system failed', alternative: 'paddle_builtin' }
  ]);
});

test('the built-in engine standing in for the system one is noticed once and offers no other engine', async () => {
  const f = managerFixture();
  f.stores.shortcuts.current[OCR_SHORTCUT] = { mode: 'toolbar', rules: [], ocr: true };
  f.stores.ocrAutoRecognize.current = true;
  await flush();

  const first = f.emit('ocr', { shortcut: OCR_SHORTCUT, appId: 'com.example', captureId: 1 });
  await flush();
  f.recognition(1).resolve({ text: '', lines: [], fallback: true });
  await first;
  assert.equal(pinPayloads(f).at(-1).notice, 'fallback');
  assert.equal(captureStatuses(f).at(-1).alternative, null);

  const second = f.emit('ocr', { shortcut: OCR_SHORTCUT, appId: 'com.example', captureId: 2 });
  await flush();
  f.recognition(2).resolve({ text: 'text', lines: [], fallback: true });
  await second;
  assert.equal(pinPayloads(f).at(-1).captureId, 2);
  assert.equal('notice' in pinPayloads(f).at(-1), false);
});

// ---------------------------------------------------------------------------------------------
// Toolbar: the real setup, preview loading, action execution and listeners of the toolbar page
// ---------------------------------------------------------------------------------------------

const toolbarSource = instanceScript('src/routes/toolbar/+page.svelte');
const toolbarCode = transpile(
  ['setup', 'loadActions', 'executeAction'].map((name) => functionNamed(toolbarSource, name)).join('\n') +
    `\nglobalThis.onShowToolbar = ${listenerFor(toolbarSource, 'show-toolbar')};` +
    `\nglobalThis.onCaptureOcr = ${listenerFor(toolbarSource, 'capture-ocr')};`
);

function toolbarFixture(onInvoke) {
  const calls = [];
  const errors = [];
  const executions = [];
  const previews = new Map();
  const previewRuns = [];
  const { localStorage } = sharedStorage();
  const context = createContext({
    console: { debug() {}, warn() {}, error: (...args) => errors.push(args) },
    crypto: { randomUUID },
    localStorage,
    SCRIPT_MARK: 'script-',
    isWindows: false,
    maxVisibleActions: 3,
    // component state the extracted functions read and write
    menuMode: false,
    docked: false,
    capture: null,
    tool: null,
    annotationCount: 0,
    actions: [],
    selection: '',
    initialized: false,
    selectionRequestId: 0,
    autoHideReady: false,
    pointerInside: false,
    // collaborators
    mapToAction: (rule) => ({ id: rule.action, label: rule.action, rule }),
    execute: async (rule, text, placement, isCurrent) => {
      if (rule.preview) {
        previewRuns.push(text);
        if (!previews.has(text)) previews.set(text, deferred());
        return previews.get(text).promise;
      }
      executions.push({ rule: plain(rule), text, current: isCurrent() });
      return '';
    },
    invoke: async (command, args) => {
      calls.push({ command, args: plain(args ?? {}) });
      return onInvoke?.(command, args);
    },
    emitTo: async () => {},
    resizeToolbar: async () => {},
    windowPlacement: async () => ({ monitor: 'primary' }),
    currentWindow: { hide: async () => calls.push({ command: 'hide' }) },
    clearAutoHideTimer() {},
    showNativeMenu: async () => {}
  });
  context.createExecutionGuard = runInContext(`${guardCode}\ncreateExecutionGuard`, context);
  runInContext(toolbarCode, context, { filename: 'toolbar.svelte' });
  return {
    context,
    calls,
    errors,
    executions,
    previewRuns,
    preview: (text) => {
      if (!previews.has(text)) previews.set(text, deferred());
      return previews.get(text);
    },
    showToolbar: (payload) => context.onShowToolbar({ payload: JSON.stringify(payload) }),
    captureOcr: (payload) => context.onCaptureOcr({ payload }),
    state: () =>
      plain({
        capture: context.capture,
        selection: context.selection,
        actions: context.actions.map(({ label }) => label)
      })
  };
}

const previewRule = () => ({ id: 'preview', action: 'snake_case', preview: true, outputMode: 'popup' });
const pinned = (captureId) => ({ rules: [], selection: '', docked: true, capture: { captureId, recognize: true } });

test('P1-4: previews finishing in reverse order cannot replace the newer capture text and actions', async () => {
  const f = toolbarFixture();
  f.showToolbar(pinned(1));
  await flush();
  const doneA = f.captureOcr({ captureId: 1, status: 'done', rules: [previewRule()], selection: 'text A' });
  await flush();
  f.showToolbar(pinned(2));
  await flush();
  const doneB = f.captureOcr({ captureId: 2, status: 'done', rules: [previewRule()], selection: 'text B' });
  await flush();

  f.preview('text B').resolve('preview B');
  await doneB;
  f.preview('text A').resolve('preview A');
  await doneA;

  assert.deepEqual(f.state(), {
    capture: { captureId: 2, status: 'done', error: '', alternative: null },
    selection: 'text B',
    actions: ['preview B']
  });
  assert.equal(f.errors.length, 0);
});

test('P1-4: a replayed result for a capture that already shows its actions changes nothing', async () => {
  const f = toolbarFixture();
  f.showToolbar(pinned(1));
  await flush();
  const done = { captureId: 1, status: 'done', rules: [previewRule()], selection: 'text A' };
  const first = f.captureOcr(done);
  f.preview('text A').resolve('preview A');
  await first;
  // a toolbar that asked for missed status gets the same result again
  await f.captureOcr({ ...done, rules: [previewRule()] });
  assert.deepEqual(f.previewRuns, ['text A'], 'previews run once');
  assert.deepEqual(f.state().actions, ['preview A']);
  assert.equal(f.state().capture.status, 'done');
});

test('P1-4: an ordinary selection that replaces a preview in progress keeps its own text', async () => {
  const f = toolbarFixture();
  f.showToolbar({ rules: [previewRule()], selection: 'first', mouse: true });
  await flush();
  f.showToolbar({ rules: [previewRule()], selection: 'second', mouse: true });
  await flush();
  f.preview('second').resolve('preview second');
  await flush();
  f.preview('first').resolve('preview first');
  await flush();

  assert.deepEqual(f.state(), { capture: null, selection: 'second', actions: ['preview second'] });
  // the replaced selection neither shows nor hides the toolbar
  assert.deepEqual(
    f.calls.map(({ command }) => command),
    ['show_toolbar_regardless']
  );
});

// a toolbar docked under pin 7, with the action clicked for the recognized text
function dockedToolbar(onClosePin) {
  const f = toolbarFixture(async (command, args) => {
    if (command === 'close_pin') return onClosePin(f, args);
  });
  Object.assign(f.context, {
    docked: true,
    capture: { captureId: 7, status: 'done', error: '', alternative: null },
    selection: 'recognized',
    selectionRequestId: 3
  });
  return f;
}

const actionFor = (rule) => ({ id: rule.action, label: rule.label ?? rule.action, rule });

test('P1-2: no output when the pin was already dismissed or replaced', async () => {
  const f = dockedToolbar(() => ({ closed: false, focusRestored: false }));
  await f.context.executeAction(actionFor({ action: 'snake_case', outputMode: 'replace' }));
  assert.deepEqual(f.calls, [
    { command: 'hide' },
    { command: 'close_pin', args: { captureId: 7, restoreFocus: true } }
  ]);
  assert.deepEqual(f.executions, []);
});

test('P1-2: a script never runs when the source application could not be focused', async () => {
  for (const outputMode of ['replace', 'popup', undefined]) {
    const f = dockedToolbar(() => ({ closed: true, focusRestored: false }));
    await f.context.executeAction(actionFor({ action: 'script-typer', outputMode }));
    assert.deepEqual(f.executions, [], String(outputMode));
  }
  const f = dockedToolbar(() => ({ closed: true, focusRestored: true }));
  await f.context.executeAction(actionFor({ action: 'script-typer', outputMode: 'replace' }));
  assert.equal(f.executions.length, 1);
});

test('P1-2: recognized text is never pasted; a replacement opens in a popup instead', async () => {
  for (const focusRestored of [false, true]) {
    const f = dockedToolbar(() => ({ closed: true, focusRestored }));
    const rule = { action: 'snake_case', outputMode: 'replace', clipboard: true };
    await f.context.executeAction(actionFor(rule));
    assert.deepEqual(
      f.executions.map(({ rule, text, current }) => [rule.outputMode, rule.clipboard, text, current]),
      [['popup', true, 'recognized', true]],
      `focus restored: ${focusRestored}`
    );
    // the saved rule itself keeps its setting
    assert.equal(rule.outputMode, 'replace');
  }

  // a previewed replacement is shown in a popup rather than typed
  const f = dockedToolbar(() => ({ closed: true, focusRestored: true }));
  await f.context.executeAction(
    actionFor({ action: 'snake_case', label: 'previewed', preview: true, outputMode: 'replace' })
  );
  assert.deepEqual(
    f.calls.map(({ command }) => command),
    ['hide', 'close_pin', 'show_popup_sameplace']
  );
  assert.equal(JSON.parse(f.calls[2].args.payload).result, 'previewed');
});

test('P1-2: the pin chosen at click time is closed, and a newer gesture during closing cancels output', async () => {
  // the toolbar moves on to capture 8 while the placement is read; pin 7 is still the one closed
  const replaced = dockedToolbar(() => ({ closed: false, focusRestored: false }));
  replaced.context.windowPlacement = async () => {
    replaced.context.capture = { captureId: 8, status: 'recognizing', error: '' };
    return {};
  };
  await replaced.context.executeAction(actionFor({ action: 'snake_case', outputMode: 'popup' }));
  assert.equal(replaced.calls.find(({ command }) => command === 'close_pin').args.captureId, 7);
  assert.deepEqual(replaced.executions, []);

  for (const [label, interrupt] of [
    ['a newer gesture', (f) => f.context.createExecutionGuard()],
    ['a newer toolbar selection', (f) => f.context.selectionRequestId++]
  ]) {
    const f = dockedToolbar((fixture) => {
      interrupt(fixture);
      return { closed: true, focusRestored: true };
    });
    await f.context.executeAction(actionFor({ action: 'snake_case', outputMode: 'popup' }));
    assert.deepEqual(f.executions, [], label);
  }
});

test('P1-2: actions from an ordinary selection keep their output mode and never touch a pin', async () => {
  const f = toolbarFixture();
  Object.assign(f.context, { selection: 'selected', selectionRequestId: 1 });
  await f.context.executeAction(actionFor({ action: 'snake_case', outputMode: 'replace' }));
  assert.deepEqual(
    f.calls.map(({ command }) => command),
    ['hide']
  );
  assert.deepEqual(
    f.executions.map(({ rule, text }) => [rule.outputMode, text]),
    [['replace', 'selected']]
  );
});

// ---------------------------------------------------------------------------------------------
// Root layout: auxiliary windows follow a language change made in the main window
// ---------------------------------------------------------------------------------------------

const LOCALE_KEY = 'PARAGLIDE_LOCALE';
const layoutSource = instanceScript('src/routes/+layout.svelte');
const followLocaleCode = transpile(
  `globalThis.mount = ${extract(layoutSource, 'locale onMount', (node, ast) =>
    ts.isCallExpression(node) &&
    node.expression.getText(ast) === 'onMount' &&
    node.arguments[0]?.getText(ast).includes('localStorageKey')
      ? node.arguments[0].getText(ast)
      : undefined
  )};`
);

test('P2-10: the stubbed locale getter matches the configured Paraglide strategy', () => {
  // Paraglide reads the shared storage first, so getLocale() already returns a new language
  // when another window's storage event arrives; the fixture's getter depends on that
  const strategy = read('vite.config.js').match(/strategy:\s*\[([^\]]*)\]/)?.[1];
  assert.match(strategy ?? '', /^\s*'localStorage'/);
});

function layoutFixture({ label = 'popup', visible = false, locale = 'en' } = {}) {
  const { storage, localStorage } = sharedStorage();
  storage.set(LOCALE_KEY, locale);
  const windowListeners = new Map();
  const documentListeners = new Map();
  const target = (listeners) => ({
    addEventListener: (type, handler) => listeners.set(type, handler),
    removeEventListener: (type, handler) => listeners.get(type) === handler && listeners.delete(type)
  });
  const state = { visible, reloads: 0 };
  const context = createContext({
    localStorage,
    localStorageKey: LOCALE_KEY,
    getLocale: () => localStorage.getItem(LOCALE_KEY) ?? 'en',
    getCurrentWindow: () => ({ label, isVisible: async () => state.visible }),
    location: { reload: () => state.reloads++ },
    window: target(windowListeners),
    document: { visibilityState: visible ? 'visible' : 'hidden', ...target(documentListeners) }
  });
  runInContext(followLocaleCode, context, { filename: 'layout.svelte' });
  const unmount = context.mount();
  return {
    state,
    unmount,
    windowListeners,
    // the main window saves the new language, then the other windows receive a storage event
    changeLanguage: async (locale, key = LOCALE_KEY) => {
      storage.set(key, locale);
      await windowListeners.get('storage')?.({ key, newValue: locale });
    },
    hide: () => {
      context.document.visibilityState = 'hidden';
      state.visible = false;
      documentListeners.get('visibilitychange')?.();
    }
  };
}

test('P2-10: a hidden auxiliary window reloads for a language change in either direction', async () => {
  for (const [from, to] of [
    ['en', 'zh-CN'],
    ['zh-CN', 'en']
  ]) {
    const f = layoutFixture({ locale: from });
    await f.changeLanguage(to);
    assert.equal(f.state.reloads, 1, `${from} to ${to}`);
  }
});

test('P2-10: a visible auxiliary window keeps its content until it is hidden', async () => {
  const f = layoutFixture({ visible: true });
  await f.changeLanguage('zh-CN');
  await f.changeLanguage('zh-CN');
  assert.equal(f.state.reloads, 0);
  f.hide();
  assert.equal(f.state.reloads, 1);
});

test('P2-10: unrelated changes, the same language, the main window and unmounted windows are left alone', async () => {
  const same = layoutFixture({ locale: 'en' });
  await same.changeLanguage('en');
  await same.changeLanguage('zh-CN', 'other-key');
  assert.equal(same.state.reloads, 0);

  const main = layoutFixture({ label: 'main' });
  assert.equal(main.windowListeners.size, 0);

  const closed = layoutFixture();
  closed.unmount();
  await closed.changeLanguage('zh-CN');
  assert.equal(closed.state.reloads, 0);
});

// ---------------------------------------------------------------------------------------------
// Shortcuts page: the real register function that copies rules into a new shortcut
// ---------------------------------------------------------------------------------------------

const registerCode = transpile(functionNamed(instanceScript('src/routes/(main)/shortcuts/+page.svelte'), 'register'));

function shortcutsPageFixture() {
  const constants = {};
  const context = createContext({ crypto: { randomUUID } });
  runInContext(`(function(exports) { ${constantsCode}\n})`, context)(constants);
  Object.assign(context, constants, {
    dropdownOpen: null,
    shortcuts: { current: {} },
    alert: ({ message }) => assert.fail(`Unexpected alert: ${message}`),
    m: { shortcut_already_registered: () => 'already registered' },
    manager: { register: async () => {}, registerKeys: async () => {} },
    isMouseShortcut: () => false,
    tick: async () => {},
    document: { querySelector: () => null }
  });
  return { shortcuts: context.shortcuts, register: runInContext(`${registerCode}\nregister`, context) };
}

test('a new OCR shortcut copies every rule except copy, cut and paste', async () => {
  const actions = [...SELECTION_ACTIONS, 'snake_case'];
  for (const ocr of [true, false]) {
    const f = shortcutsPageFixture();
    const target = 'Meta+Shift+KeyY';
    f.shortcuts.current[KEYBOARD_SHORTCUT] = {
      mode: 'quiet',
      rules: actions.map((action) => actionRule(KEYBOARD_SHORTCUT, action))
    };
    await f.register(target, KEYBOARD_SHORTCUT, ocr);
    const copied = f.shortcuts.current[target].rules;
    assert.deepEqual(
      copied.map((rule) => rule.action),
      ocr ? ['snake_case'] : actions,
      `OCR: ${ocr}`
    );
    assert.ok(copied.every((rule) => rule.shortcut === target && rule.id !== rule.action));
  }
});

// ---------------------------------------------------------------------------------------------
// Pin page: recognized text is redrawn in the colors of the capture
// ---------------------------------------------------------------------------------------------

const pinSource = instanceScript('src/routes/pin/+page.svelte');
const constantNamed = (source, name) =>
  extract(source, `const ${name}`, (node, ast) =>
    ts.isVariableStatement(node) && node.declarationList.declarations.some((d) => d.name.getText(ast) === name)
      ? node.getText(ast)
      : undefined
  );
const pickLineColors = runInContext(
  transpile(
    `${constantNamed(pinSource, 'MIN_TEXT_CONTRAST')}\n${functionNamed(pinSource, 'pickLineColors')}\npickLineColors`
  ),
  createContext({})
);

// RGBA pixels of a line: background everywhere, with an anti-aliased stroke of text in the middle row
function linePixels(width, height, background, ink) {
  const data = new Uint8ClampedArray(width * height * 4);
  for (let i = 0; i < width * height; i++) data.set([...background, 255], i * 4);
  const row = Math.floor(height / 2);
  for (let x = 2; x < width - 2; x++) {
    // alternate full ink with a half-covered edge pixel
    const coverage = x % 2 ? 1 : 0.5;
    const color = background.map((b, c) => Math.round(b + (ink[c] - b) * coverage));
    data.set([...color, 255], (row * width + x) * 4);
  }
  return data;
}

test('line colors come from the capture: edges for the background, the strongest ink for the text', () => {
  assert.deepEqual(plain(pickLineColors(linePixels(12, 7, [255, 255, 255], [20, 20, 20]), 12, 7)), {
    background: 'rgb(255 255 255)',
    foreground: 'rgb(20 20 20)'
  });
  // light text on a dark editor background, ignoring the anti-aliased pixels
  assert.deepEqual(plain(pickLineColors(linePixels(12, 7, [30, 31, 36], [220, 220, 210]), 12, 7)), {
    background: 'rgb(30 31 36)',
    foreground: 'rgb(220 220 210)'
  });
  // a stray pixel on the edge does not change the background
  const noisy = linePixels(12, 7, [250, 250, 250], [0, 0, 200]);
  noisy.set([0, 0, 0, 255], 0);
  assert.equal(pickLineColors(noisy, 12, 7).background, 'rgb(250 250 250)');
});

test('text that would be hard to read on its sampled background falls back to black or white', () => {
  // no ink at all: the text color would equal the background
  assert.equal(pickLineColors(linePixels(8, 5, [255, 255, 255], [255, 255, 255]), 8, 5).foreground, 'rgb(0 0 0)');
  assert.equal(pickLineColors(linePixels(8, 5, [10, 10, 10], [40, 40, 40]), 8, 5).foreground, 'rgb(255 255 255)');
  // empty or truncated pixel data has no colors
  assert.equal(pickLineColors(new Uint8ClampedArray(0), 0, 0), null);
  assert.equal(pickLineColors(new Uint8ClampedArray(8), 4, 4), null);
});

// ---------------------------------------------------------------------------------------------
// Pin page: annotation history
// ---------------------------------------------------------------------------------------------

const historyCommand = runInContext(
  transpile(`${functionNamed(pinSource, 'historyCommand')}\nhistoryCommand`),
  createContext({})
);
const keyPress = (key, modifiers = {}) => ({ key, metaKey: false, ctrlKey: false, shiftKey: false, ...modifiers });

test('Cmd/Ctrl+Z undoes, while Cmd/Ctrl+Shift+Z and Ctrl+Y redo instead of undoing again', () => {
  for (const modifier of ['metaKey', 'ctrlKey']) {
    assert.equal(historyCommand(keyPress('z', { [modifier]: true })), 'undo');
    // with Shift held the key may be reported in either case
    assert.equal(historyCommand(keyPress('Z', { [modifier]: true, shiftKey: true })), 'redo');
    assert.equal(historyCommand(keyPress('z', { [modifier]: true, shiftKey: true })), 'redo');
  }
  assert.equal(historyCommand(keyPress('y', { ctrlKey: true })), 'redo');
  // Cmd+Y is not redo on macOS, and keys without a modifier are left alone
  assert.equal(historyCommand(keyPress('y', { metaKey: true })), null);
  assert.equal(historyCommand(keyPress('z')), null);
  assert.equal(historyCommand(keyPress('c', { metaKey: true })), null);
});

// the real undo, redo and pointer release of the pin page, drawing rectangles named by their color
function pinHistoryFixture() {
  const context = createContext({ reports: [] });
  runInContext(
    transpile(`
      let shapes = [];
      let undone = [];
      let drawing = null;
      let drag = null;
      let dragPointer = null;
      function reportAnnotations() {
        reports.push(shapes.length);
      }
      ${functionNamed(pinSource, 'isVisibleShape')}
      ${functionNamed(pinSource, 'undo')}
      ${functionNamed(pinSource, 'redo')}
      ${functionNamed(pinSource, 'handlePointerUp')}
      globalThis.pin = {
        draw(color) {
          drawing = { tool: 'rectangle', color, width: 2, points: [{ x: 0, y: 0 }, { x: 10, y: 10 }] };
          handlePointerUp();
        },
        undo,
        redo,
        shapes: () => shapes.map((shape) => shape.color)
      };`),
    context
  );
  return context;
}

test('redo brings back undone annotations in order until a new one is drawn', () => {
  const { pin, reports } = pinHistoryFixture();
  pin.draw('a');
  pin.draw('b');
  pin.draw('c');
  pin.undo();
  pin.undo();
  assert.deepEqual(plain(pin.shapes()), ['a']);
  pin.redo();
  assert.deepEqual(plain(pin.shapes()), ['a', 'b']);
  // a new annotation drops what was left to redo
  pin.draw('d');
  pin.redo();
  assert.deepEqual(plain(pin.shapes()), ['a', 'b', 'd']);
  for (let i = 0; i < 4; i++) pin.undo();
  assert.deepEqual(plain(pin.shapes()), []);
  for (let i = 0; i < 4; i++) pin.redo();
  assert.deepEqual(plain(pin.shapes()), ['a', 'b', 'd']);
  // the toolbar's undo button follows every change, and only changes
  assert.deepEqual(reports, [1, 2, 3, 2, 1, 2, 3, 2, 1, 0, 1, 2, 3]);
});

// ---------------------------------------------------------------------------------------------
// Pin page: copied selections join lines the way the recognized text does
// ---------------------------------------------------------------------------------------------

const pinText = runInContext(
  transpile(
    `${functionNamed(pinSource, 'shownLines')}\n${functionNamed(pinSource, 'joinSelectedLines')}\n({ shownLines, joinSelectedLines })`
  ),
  createContext({})
);
const ocrLine = (text, separator, size = 10) => ({ text, x: 0, y: 0, width: size, height: size, angle: 0, separator });

test('a selection across fragments of one row keeps the space or no space the full text has', () => {
  // "用户名：张三 Status: Active\n截图识字" as the engine split it
  const separators = [' ', '\n', '', ''];
  const select = (...parts) => pinText.joinSelectedLines(parts, separators);
  assert.equal(
    select({ index: 0, text: '张三' }, { index: 1, text: 'Status' }),
    '张三 Status',
    'fragments of a row are no longer split onto separate lines'
  );
  assert.equal(select({ index: 1, text: 'Active' }, { index: 2, text: '截图' }), 'Active\n截图');
  assert.equal(select({ index: 2, text: '截图' }, { index: 3, text: '识字' }), '截图识字');
  assert.equal(select({ index: 1, text: 'Status: Active' }), 'Status: Active');
  // a line left out between two selected parts still ends its row
  assert.equal(select({ index: 0, text: 'A' }, { index: 2, text: 'B' }), 'A\nB');
});

test('lines the text layer cannot show hand their line break to the line before them', () => {
  const shown = pinText.shownLines([
    ocrLine('left', ' '),
    ocrLine('  ', '\n'),
    ocrLine('next', ' '),
    ocrLine('flat', '\n', 0),
    ocrLine('last', '')
  ]);
  assert.deepEqual(
    plain(shown).map(({ text, separator }) => [text, separator]),
    [
      ['left', '\n'],
      ['next', '\n'],
      ['last', '']
    ]
  );
  // nothing before a left-out first line to take its break
  assert.deepEqual(plain(pinText.shownLines([ocrLine('', '\n'), ocrLine('only', '')])).length, 1);
});
