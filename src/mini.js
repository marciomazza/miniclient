// mini's page-side helpers, injected into every document before the page's own scripts.
(() => {
    // Servo runs user scripts each time a <head> joins the document, as after `document.open()`.
    if (globalThis.__mini) return;
    const indirectEval = eval;

    // Element handles: an `Element` on the Rust side names its node by one of these ids.
    const ids = new WeakMap();
    const refs = new Map();
    let nextId = 1;
    const ref = (el) => {
        if (el == null) return null;
        let id = ids.get(el);
        if (id === undefined) {
            id = nextId++;
            ids.set(el, id);
            refs.set(id, new WeakRef(el));
        }
        return id;
    };
    const deref = (id) => {
        const el = refs.get(id)?.deref();
        if (!el || !el.isConnected) {
            refs.delete(id);
            return null;
        }
        return el;
    };

    // What a settle waits for: requests in flight, including the body read (htmx swaps after
    // `await response.text()`), and short timers (htmx `delay:`, debounces). Longer timers and
    // intervals are background work a test should not wait for.
    const setTimeout_ = globalThis.setTimeout;
    const clearTimeout_ = globalThis.clearTimeout;
    const timers = new Set();
    let requests = 0;
    const track = (promise) => {
        requests++;
        return promise.finally(() => requests--);
    };
    const fetch_ = globalThis.fetch;
    globalThis.fetch = function (...args) {
        return track(fetch_.apply(this, args));
    };
    for (const name of ["arrayBuffer", "blob", "bytes", "formData", "json", "text"]) {
        const read = Response.prototype[name];
        if (read)
            Response.prototype[name] = function () {
                return track(read.call(this));
            };
    }
    const send = XMLHttpRequest.prototype.send;
    XMLHttpRequest.prototype.send = function (...args) {
        requests++;
        this.addEventListener("loadend", () => requests--, { once: true });
        try {
            return send.apply(this, args);
        } catch (err) {
            requests--;
            throw err;
        }
    };
    globalThis.setTimeout = function (fn, ms, ...args) {
        const id = setTimeout_.call(
            globalThis,
            function () {
                timers.delete(id);
                return typeof fn === "function" ? fn.apply(this, args) : indirectEval(String(fn));
            },
            ms,
        );
        if (!(Number(ms) > 1000)) timers.add(id);
        return id;
    };
    globalThis.clearTimeout = function (id) {
        timers.delete(id);
        return clearTimeout_.call(globalThis, id);
    };

    // `JSON.stringify` answers `undefined` for a function, a Symbol or an `undefined` member and
    // `null` for `NaN`/`Infinity`, each of which would reach Python as a plausible value that is
    // not what JS had. The replacer throws instead, tagged so a refusal is not read as a throw
    // from the page's own getters or `toJSON`.
    class Refusal extends Error {}
    const marshal = (value) =>
        JSON.stringify(value, function (key, val) {
            const fail = (what) => {
                const at = key === "" ? "the top level" : `key '${key}'`;
                throw new Refusal(
                    `cannot marshal ${what} to Python at ${at}: eval returns JSON values`,
                );
            };
            if (typeof val === "function") fail("a function");
            if (typeof val === "symbol") fail("a Symbol");
            if (typeof val === "bigint") fail("a BigInt");
            if (val === undefined) fail("undefined");
            if (typeof val === "number" && !Number.isFinite(val)) fail(String(val));
            // A Map, a typed array, a boxed primitive or any class instance serializes to
            // something that is not it. `toJSON` ran already, so a Date is a string by now.
            if (val !== null && typeof val === "object") {
                const proto = Object.getPrototypeOf(val);
                if (proto !== Object.prototype && proto !== Array.prototype && proto !== null) {
                    const name = val.constructor ? val.constructor.name : "an object";
                    fail(`${name} (not a plain object or array)`);
                }
                // The replacer is never handed a symbol-keyed value, only the object holding it.
                const symbols = Object.getOwnPropertySymbols(val).filter((s) =>
                    Object.prototype.propertyIsEnumerable.call(val, s),
                );
                if (symbols.length) fail(`a Symbol key (${String(symbols[0].description)})`);
            }
            return val;
        });

    const describe = (error) => {
        let name, message, stack;
        try {
            if (error !== null && typeof error === "object") ({ name, message, stack } = error);
        } catch {}
        let text;
        try {
            text = String(error);
        } catch {
            text = "uncaught exception";
        }
        return { name, message, stack, text };
    };

    const finish = (value) => {
        if (value === undefined || value === null) return { ok: null };
        try {
            return { ok: marshal(value) };
        } catch (error) {
            return error instanceof Refusal
                ? { refusal: error.message }
                : { error: describe(error) };
        }
    };

    // Servo does not invalidate `:has()` after a DOM or form-state change, so an eval reading
    // style or layout would see the stale result. Before an eval, a change since the last one
    // forces a full restyle, but only when a `:has()` rule exists, since that costs a cascade.
    let changed = false;
    const markChanged = () => (changed = true);
    const observer = new MutationObserver(markChanged);
    observer.observe(document, {
        subtree: true,
        childList: true,
        attributes: true,
        characterData: true,
    });
    // State that `:checked`, `:focus`, `:target` and the like read, which no mutation reports.
    for (const type of ["input", "change", "focusin", "focusout", "reset", "toggle"])
        addEventListener(type, markChanged, { capture: true });
    for (const [proto, names] of [
        [HTMLInputElement.prototype, ["checked", "indeterminate", "value"]],
        [HTMLSelectElement.prototype, ["selectedIndex", "value"]],
        [HTMLOptionElement.prototype, ["selected"]],
        [HTMLTextAreaElement.prototype, ["value"]],
    ]) {
        for (const name of names) {
            const { set, ...descriptor } = Object.getOwnPropertyDescriptor(proto, name);
            Object.defineProperty(proto, name, {
                ...descriptor,
                set(value) {
                    markChanged();
                    set.call(this, value);
                },
            });
        }
    }
    const containsHas = (rules) => {
        for (const rule of rules) {
            if (/:has\(/i.test(rule.selectorText ?? "")) return true;
            // Servo does not expose an imported sheet's rules.
            if (rule instanceof CSSImportRule) return true;
            if (rule.cssRules && containsHas(rule.cssRules)) return true;
        }
        return false;
    };
    // shortcut: watches the document only, not shadow trees; extend if a test needs one.
    const usesHas = () =>
        [...document.styleSheets, ...document.adoptedStyleSheets].some((sheet) => {
            try {
                return containsHas(sheet.cssRules);
            } catch {
                // A cross-origin sheet hides its rules; assume the worst.
                return true;
            }
        });
    // Any change to the sheet list makes Servo rebuild the author cascade and restyle the
    // whole document, so a universal rule is as cheap as one aimed at the `:has()` subjects.
    const restyleSheet = new CSSStyleSheet();
    restyleSheet.replaceSync("* {}");
    // `:target` follows the URL, and `hashchange` may not have fired yet when the next eval runs.
    let url = location.href;
    const restyleIfChanged = () => {
        if (!(changed || observer.takeRecords().length || url !== location.href)) return;
        changed = false;
        url = location.href;
        if (!usesHas()) return;
        const adopted = document.adoptedStyleSheets;
        document.adoptedStyleSheets = [...adopted, restyleSheet];
        document.adoptedStyleSheets = adopted;
    };

    // Evals cross as JSON text. A promise answer is parked here and collected by `take`.
    const pending = new Map();
    let seq = 0;
    const run = (source, awaitPromise) => {
        restyleIfChanged();
        let value;
        try {
            // Indirect, so the script runs at global scope like a separate `<script>`.
            value = indirectEval(source);
        } catch (error) {
            return JSON.stringify({ error: describe(error) });
        }
        if (awaitPromise && value !== null && typeof value?.then === "function") {
            const id = ++seq;
            pending.set(id, null);
            Promise.resolve(value).then(
                (v) => pending.set(id, finish(v)),
                (e) => pending.set(id, { error: describe(e) }),
            );
            return JSON.stringify({ pending: id });
        }
        return JSON.stringify(finish(value));
    };
    const take = (id) => {
        if (!pending.has(id)) return JSON.stringify({ gone: true });
        const result = pending.get(id);
        if (result === null) return JSON.stringify({ wait: true });
        pending.delete(id);
        return JSON.stringify(result);
    };

    const element = (handle) => {
        const el = deref(handle);
        if (!el) throw new Error("Element not found (handle " + handle + ")");
        return el;
    };

    // Rust callables registered on the runtime, reached through a synchronous request the
    // engine answers itself.
    const bindRust = (name) => {
        globalThis[name] = (...args) => {
            const xhr = new XMLHttpRequest();
            xhr.open("POST", "/__mini_rust/" + encodeURIComponent(name), false);
            xhr.send(JSON.stringify(args));
            return JSON.parse(xhr.responseText);
        };
    };

    // The eval asking this can run ahead of tasks the page already queued, such as a form's
    // planned navigation, so idle counts only once a zero timer queued after them has run.
    // `fresh` starts a settle, so a probe left by an abandoned one cannot answer for it.
    let probe = null;
    const busy = (fresh) => {
        if (fresh) probe = null;
        const count = timers.size + requests;
        if (count) {
            probe = null;
            return count;
        }
        if (probe?.done) {
            probe = null;
            return 0;
        }
        if (!probe) {
            const armed = (probe = { done: false });
            setTimeout_.call(globalThis, () => (armed.done = true), 0);
        }
        return 1;
    };

    Object.defineProperty(globalThis, "__mini", {
        value: Object.freeze({
            ref,
            deref,
            run,
            take,
            bindRust,
            busy,
            async withElement(handle, action) {
                await action(element(handle));
            },
            submit(handle) {
                const el = element(handle);
                if (el.tagName !== "FORM") {
                    throw new Error(
                        "requestSubmit() only works on <form> elements (handle " + handle + ")",
                    );
                }
                el.requestSubmit();
            },
        }),
    });
})();
