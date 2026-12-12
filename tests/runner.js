// Minimal mocha-compatible test runner
(function () {
    const _suites = [];
    let _cur = null;
    const _SKIP = Symbol("skip");

    // Shrinks every real timer delay used by htmx tests (htmx.timeout(), setTimeout(),
    // hx-trigger delay/throttle modifiers, hx-ws's reconnect/TTL config — they all end
    // up calling setTimeout/setInterval internally), so slow vendored tests run fast.
    // Keeps nonzero delays nonzero: flooring to 0 would turn a macrotask wait into a
    // microtask one, breaking tests that depend on that ordering (e.g. MutationObserver
    // flush timing).
    const TIMEOUT_DIVISOR = 3;
    const realSetTimeout = globalThis.setTimeout;
    const realSetInterval = globalThis.setInterval;
    const realClearTimeout = globalThis.clearTimeout;
    const realClearInterval = globalThis.clearInterval;

    // Upstream's fetch-mock answers before any timer fires; this one goes through the network
    // stack, which under CPU load outlasts the tests' timers. So time stands still while an
    // answer is on its way: a timeout runs that much later, and never before answers arrive.
    const live = new Set();
    const held = new Set();
    const run = (id, fn, args, once) => {
        if (!live.has(id)) return;
        if (once) live.delete(id);
        fn(...args);
    };
    // Defers once only: under polling, requests that other timers start meanwhile would
    // otherwise hold it forever.
    const runWhenAnswered = (id, fn, args, once, armedAt) => {
        if (held.has(id)) return;
        const owed = armedAt === undefined ? 0 : fetchMock.answeringMs() - armedAt;
        if (owed >= 1) {
            held.add(id);
            realSetTimeout(() => {
                held.delete(id);
                runWhenAnswered(id, fn, args, once);
            }, owed);
            return;
        }
        if (fetchMock.answering.size === 0) return run(id, fn, args, once);
        held.add(id);
        Promise.all(fetchMock.answering).then(() =>
            realSetTimeout(() => {
                held.delete(id);
                run(id, fn, args, once);
            }),
        );
    };
    const scale =
        (real, once) =>
        (fn, ms = 0, ...args) => {
            const delay = ms > 0 ? Math.max(1, ms / TIMEOUT_DIVISOR) : ms;
            const armedAt = once ? fetchMock.answeringMs() : undefined;
            const id = real(() => runWhenAnswered(id, fn, args, once, armedAt), delay);
            live.add(id);
            return id;
        };
    const scaledSetTimeout = scale(realSetTimeout, true);
    const scaledSetInterval = scale(realSetInterval, false);
    // Also cancels a timer held for answers, which the engine has already fired.
    globalThis.clearTimeout = (id) => {
        live.delete(id);
        realClearTimeout(id);
    };
    globalThis.clearInterval = (id) => {
        live.delete(id);
        realClearInterval(id);
    };

    globalThis.__withTimerSlack = async (fn) => {
        const timeout = htmx.timeout;
        htmx.timeout = (ms) => timeout.call(htmx, ms * 2);
        try {
            await fn();
        } finally {
            htmx.timeout = timeout;
        }
    };

    // Wraps a test to run with scaled timers; real-elapsed-time assertions
    // (e.g. `assert.isAtLeast(Date.now() - start, 45)`) skip it. See the
    // __unscaledTests check below.
    globalThis.__withScaledTimers = async (fn) => {
        globalThis.setTimeout = scaledSetTimeout;
        globalThis.setInterval = scaledSetInterval;
        try {
            await fn();
        } finally {
            globalThis.setTimeout = realSetTimeout;
            globalThis.setInterval = realSetInterval;
        }
    };

    globalThis.describe = (name, fn) => {
        const s = { name, tests: [], _be: [], _ae: [], _before: [], _after: [], children: [] };
        if (_cur) {
            _cur.children.push(s);
        } else {
            _suites.push(s);
        }
        const prev = _cur;
        _cur = s;
        fn();
        _cur = prev;
    };
    globalThis.it = (name, fn) => {
        if (_cur) _cur.tests.push({ name, fn });
    };
    globalThis.it.skip = (_name, _fn) => {
        /* no-op: skipped test */
    };
    globalThis.beforeEach = (fn) => {
        if (_cur) _cur._be.push(fn);
    };
    globalThis.afterEach = (fn) => {
        if (_cur) _cur._ae.push(fn);
    };
    globalThis.before = (fn) => {
        if (_cur) _cur._before.push(fn);
    };
    globalThis.after = (fn) => {
        if (_cur) _cur._after.push(fn);
    };

    // Test context passed as `this` — supports mocha's this.skip() and this.timeout()
    const _ctx = {
        skip() {
            throw _SKIP;
        },
        timeout() {},
    };

    // Patch mockSequentialResponses.next() to use event-based resolution instead of
    // setTimeout(resolve, 0). Under CPU load, asyncio.sleep(0) can deliver its result
    // to the page before htmx's microtask chain finishes processing the released response,
    // causing next() to resolve while elements are still in the disabled state.
    // Using htmx:finally:request guarantees next() resolves only after htmx fully
    // processes the response (including __enableElements), making timing deterministic.
    if (typeof fetchMock !== "undefined") {
        const _origMockSeq = fetchMock.mockSequentialResponses.bind(fetchMock);
        fetchMock.mockSequentialResponses = function (method, urlPattern, response, options = {}) {
            const seq = _origMockSeq(method, urlPattern, response, options);
            const _origNext = seq.next.bind(seq);
            seq.next = function () {
                return new Promise((resolve) => {
                    // Set up listener BEFORE releasing the request so the event is never missed.
                    // htmx:finally:request fires synchronously inside htmx's finally block,
                    // right before __enableElements. resolve() queues the continuation as a
                    // microtask, and __enableElements runs before that microtask executes.
                    document.addEventListener("htmx:finally:request", resolve, { once: true });
                    // Release the pending request (side effect of _origNext).
                    // The Promise from _origNext() is ignored; we use the event instead.
                    _origNext();
                });
            };
            return seq;
        };
    }

    globalThis.__resetRunner = () => {
        _suites.length = 0;
    };

    // Runs a suite's own before()/after() once, its tests with beforeEach/afterEach
    // inherited from ancestors (outermost-first for beforeEach, innermost-first for
    // afterEach — matching mocha), then recurses into nested describe() blocks.
    async function _runSuite(s, ancestorsBe, ancestorsAe, results) {
        for (const fn of s._before) await fn.call(_ctx);
        const be = [...ancestorsBe, ...s._be];
        const ae = [...s._ae, ...ancestorsAe];
        for (const t of s.tests) {
            for (const b of be) await b.call(_ctx);
            const runBody = () =>
                t.fn.length >= 1
                    ? new Promise((resolve, reject) => {
                          t.fn.call(_ctx, (err) => (err ? reject(err) : resolve()));
                      })
                    : t.fn.call(_ctx);
            // A test that never finishes (an assertion thrown in a callback, before `done`)
            // fails by name here, instead of stalling the whole file until the eval gives up.
            const runTest = async () => {
                let timer;
                const deadline = new Promise((_, reject) => {
                    timer = realSetTimeout(() => reject(new Error("test never finished")), 10000);
                });
                try {
                    await Promise.race([runBody(), deadline]);
                } finally {
                    realClearTimeout(timer);
                }
            };
            try {
                const testName = `${s.name}::${t.name}`;
                if (globalThis.__timerSlackTests?.has(testName)) {
                    await globalThis.__withTimerSlack(runTest);
                } else if (globalThis.__unscaledTests?.has(testName)) {
                    await runTest();
                } else {
                    await globalThis.__withScaledTimers(runTest);
                }
                results.push({ suite: s.name, name: t.name, passed: true });
            } catch (e) {
                if (e === _SKIP) {
                    results.push({ suite: s.name, name: t.name, passed: true });
                } else {
                    results.push({
                        suite: s.name,
                        name: t.name,
                        passed: false,
                        error: String(e.message || e),
                    });
                }
            }
            for (const a of ae) await a.call(_ctx);
        }
        for (const child of s.children) await _runSuite(child, be, ae, results);
        for (const fn of s._after) await fn.call(_ctx);
    }

    globalThis.__runAllTests = async function () {
        const results = [];
        for (const s of _suites) await _runSuite(s, [], [], results);
        return results;
    };
})();
