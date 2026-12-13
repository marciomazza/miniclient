// mini's page-side helpers, injected into every document before the page's own scripts.
(() => {
    // mini's Servo patch defines the engine's hooks for this script only.
    const native = globalThis.__miniNative;
    delete globalThis.__miniNative;
    // Servo runs user scripts each time a <head> joins the document, as after `document.open()`.
    if (globalThis.__mini) return;
    if (!native) throw new Error("mini.js: the engine defined no __miniNative hooks");
    const indirectEval = eval;

    // What a settle waits for: requests in flight, including the body read (htmx swaps after
    // `await response.text()`), and short timeouts (htmx `delay:`, debounces), which the engine
    // counts. Longer timers and intervals are background work a test should not wait for.
    const setTimeout_ = globalThis.setTimeout;
    let requests = 0;
    // The timers a settle's step made due, which hold it until they have run.
    let hurried = 0;
    // Wakes the engine's waits on the page. Only an answer of "not yet" (`notYet`) arms it; the
    // engine wakes them itself as a timer runs or is cleared and as the last load ends.
    let waiting = false;
    const signal = native.notify;
    const notYet = (answer) => {
        waiting = true;
        return answer;
    };
    const wake = () => {
        if (!waiting) return;
        waiting = false;
        signal();
    };
    // Short timers left do not hold the wake back: a settle may fast-forward them. The engine
    // wakes the wait itself after each timer task.
    const wakeIfIdle = () => {
        if (!requests && !hurried) wake();
    };
    // A subresource holds a settle's clock until its load or error event reaches the document, or
    // the engine wakes the wait as the document's last load ends (a CSS image fires no event).
    // shortcut: media and off-document elements wait for the settle's recheck; hook them if needed.
    for (const type of ["load", "error"]) document.addEventListener(type, wakeIfIdle, true);
    // Finite CSS animations and transitions of up to 1 s hold a settle as short timers do, and
    // their events hold its clock until dispatched, so they come before later timers.
    for (const type of [
        ...["animationstart", "animationiteration", "animationend", "animationcancel"],
        ...["transitionrun", "transitionstart", "transitionend", "transitioncancel"],
    ])
        document.addEventListener(type, wakeIfIdle, true);
    const done = () => {
        requests--;
        wakeIfIdle();
    };
    const track = (promise) => {
        requests++;
        return promise.finally(done);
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
        this.addEventListener("loadend", done, { once: true });
        try {
            return send.apply(this, args);
        } catch (err) {
            requests--;
            throw err;
        }
    };

    // Runs the page's engine-kept clock ahead in whole ms, to the first timer or to the end of a
    // finite CSS animation due before it, so no timer sees less time gone by than its delay.
    // Answers false once the step would overrun the settle's `budget` (ms).
    let advanced = 0;
    const fastForward = (budget, animationEnd, timerDue) => {
        const animationFirst = animationEnd >= 0 && (timerDue < 0 || animationEnd < timerDue);
        const step = Math.max(0, Math.ceil(animationFirst ? animationEnd : timerDue));
        if (advanced + step > budget) {
            advanced = budget;
            return false;
        }
        advanced += step;
        // Events of an animation ending within the timer's ms wait for the timer to run first.
        native.advanceClock(step, animationFirst);
        hurried = native.timers(1000)[2];
        return true;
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
            Promise.resolve(value)
                .then(
                    (v) => pending.set(id, finish(v)),
                    (e) => pending.set(id, { error: describe(e) }),
                )
                .then(wake);
            return notYet(JSON.stringify({ pending: id }));
        }
        return JSON.stringify(finish(value));
    };
    const take = (id) => {
        if (!pending.has(id)) return JSON.stringify({ gone: true });
        const result = pending.get(id);
        if (result === null) return notYet(JSON.stringify({ wait: true }));
        pending.delete(id);
        return JSON.stringify(result);
    };

    // Rust callables registered on the runtime, run synchronously on this page's script thread.
    const bindRust = (name) => {
        globalThis[name] = (...args) => JSON.parse(native.call(name, JSON.stringify(args)));
    };
    // Before the document's own scripts, which may call them.
    for (const name of native.names()) bindRust(name);

    // The eval asking this can run ahead of tasks the page already queued, such as a form's
    // planned navigation, so idle counts only once a zero timer queued after them has run.
    // `fresh` starts a settle, so a probe left by an abandoned one cannot answer for it.
    // A settle may advance the clock by up to `budget` ms in all, and only once the document
    // has loaded; past that, short timers are waited out in real time.
    let probe = null;
    const busy = (fresh, budget) => {
        if (fresh) {
            probe = null;
            advanced = 0;
        }
        const [held, animationEnd, events] = native.animations(1000);
        // The probe is a short timeout of its own, due at once until it runs.
        const probing = probe && !probe.done ? 1 : 0;
        let timeouts, timerDue;
        [timeouts, timerDue, hurried] = native.timers(1000);
        const count = Math.max(0, timeouts - probing) + requests + hurried + held + events;
        const advance = advanced < budget && document.readyState === "complete";
        if (requests || hurried || events || (count && !advance)) {
            probe = null;
            return notYet(count);
        }
        if (probe?.done) {
            probe = null;
            if (!count) return 0;
            fastForward(budget, animationEnd, timerDue);
            return notYet(count);
        }
        if (!probe) {
            const armed = (probe = { done: false });
            setTimeout_.call(
                globalThis,
                () => {
                    armed.done = true;
                    wake();
                },
                0,
            );
        }
        return notYet(1);
    };

    // An eval that found no `__mini` yet waits for this.
    signal();

    Object.defineProperty(globalThis, "__mini", {
        value: Object.freeze({
            run,
            take,
            bindRust,
            busy,
        }),
    });
})();
