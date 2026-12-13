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
    // `await response.text()`), and short timers (htmx `delay:`, debounces). Longer timers and
    // intervals are background work a test should not wait for.
    const setTimeout_ = globalThis.setTimeout;
    const clearTimeout_ = globalThis.clearTimeout;
    const timers = new Set();
    let requests = 0;
    // Wakes the engine's waits on the page. Only an answer of "not yet" (`notYet`) arms it, so a
    // page nobody waits on sends none.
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
    // Short timers left do not hold the wake back: a settle may fast-forward them.
    const wakeIfIdle = () => {
        if (!requests && !hurried) wake();
    };
    // A subresource holds a settle's clock until the task firing its load or error event, on the
    // document since an element's `load` never reaches the window, or until the engine wakes it at
    // the end of the document's last such load, as for a CSS image, which fires none.
    // shortcut: a media element fires none of these, and an element outside the document fires
    // them off it, so those wait for the settle's recheck; hook them if needed.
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

    // Settles run the page's engine-kept clock ahead, in whole ms so `Date` stays exact; every
    // page clock and CSS animation reads it, so no timer sees less time gone by than its delay.
    // This document counts from where the clock stood when it began, as its timeline does.
    const clock = native.clock;
    const clockOrigin = native.clockOrigin();
    const gained = () => clock() - clockOrigin;
    const realNow = performance.now.bind(performance);
    const virtualNow = () => realNow() + gained();
    const performanceNow = Performance.prototype.now;
    Performance.prototype.now = function () {
        return performanceNow.call(this) + gained();
    };
    const Date_ = Date;
    const dateNow = Date_.now;
    Date_.now = () => dateNow() + clock();
    globalThis.Date = new Proxy(Date_, {
        construct: (target, args, newTarget) =>
            Reflect.construct(target, args.length ? args : [Date_.now()], newTarget),
        apply: () => new Date_(Date_.now()).toString(),
    });
    Date_.prototype.constructor = globalThis.Date;
    const requestAnimationFrame_ = globalThis.requestAnimationFrame;
    globalThis.requestAnimationFrame = function (callback) {
        if (typeof callback !== "function") return requestAnimationFrame_.call(this, callback);
        return requestAnimationFrame_.call(this, (time) => callback(time + gained()));
    };
    // shortcut: adds the offset at read rather than at the event's creation, which differ only
    // for an event kept across a settle; record it per event if a page compares those.
    const timeStamp = Object.getOwnPropertyDescriptor(Event.prototype, "timeStamp");
    Object.defineProperty(Event.prototype, "timeStamp", {
        ...timeStamp,
        get() {
            return timeStamp.get.call(this) + gained();
        },
    });

    // Every pending timeout and interval by the id the page holds, each run by one-shot engine
    // timers so a settle can fire it ahead of time.
    const scheduled = new Map();
    let hurried = 0;
    let lastOrder = 0;
    let nesting = 0;
    const unhurry = (timer) => {
        if (timer.hurried) hurried--;
        timer.hurried = false;
    };
    const forget = (id) => {
        const timer = scheduled.get(id);
        scheduled.delete(id);
        timers.delete(id);
        if (timer) unhurry(timer);
        return timer;
    };
    // `ms` is already a WebIDL long; the 4 ms clamp of nested timers is HTML's.
    const arm = (timer, ms) => {
        ms = Math.max(0, ms);
        if (nesting > 5 && ms < 4) ms = 4;
        timer.nesting = nesting + 1;
        timer.due = virtualNow() + ms;
        timer.order = ++lastOrder;
        return (timer.engine = setTimeout_.call(globalThis, timer.fire, ms));
    };
    const schedule = (fn, ms, args, repeat) => {
        const run =
            typeof fn === "function"
                ? () => fn.apply(globalThis, args)
                : () => indirectEval(String(fn));
        const timer = { hurried: false };
        timer.fire = () => {
            unhurry(timer);
            if (!repeat) forget(id);
            nesting = timer.nesting;
            try {
                run();
            } finally {
                if (repeat && scheduled.has(id)) arm(timer, ms);
                nesting = 0;
                wakeIfIdle();
            }
        };
        const id = arm(timer, ms);
        scheduled.set(id, timer);
        if (!repeat && ms <= 1000) timers.add(id);
        return id;
    };
    globalThis.setTimeout = function (fn, ms, ...args) {
        return schedule(fn, ms | 0, args, false);
    };
    globalThis.setInterval = function (fn, ms, ...args) {
        return schedule(fn, ms | 0, args, true);
    };
    // Timeouts and intervals share one id pool, so either function clears either kind.
    globalThis.clearTimeout = globalThis.clearInterval = function (id) {
        id |= 0;
        clearTimeout_.call(globalThis, forget(id)?.engine ?? id);
        wakeIfIdle();
    };
    // Fires the timer due first, long ones and intervals included, the first armed on a tie, or
    // runs the clock to the end of a finite CSS animation due before it, for the next frame to
    // end. Answers false once the step would overrun the settle's `budget` (ms).
    let advanced = 0;
    const fastForward = (budget, animationEnd) => {
        let next;
        for (const timer of scheduled.values())
            if (
                !next ||
                timer.due < next.due ||
                (timer.due === next.due && timer.order < next.order)
            )
                next = timer;
        const now = virtualNow();
        const animationFirst = animationEnd >= 0 && (!next || now + animationEnd < next.due);
        const step = Math.max(0, Math.ceil(animationFirst ? animationEnd : next.due - now));
        if (advanced + step > budget) {
            advanced = budget;
            return false;
        }
        advanced += step;
        // Events of an animation ending within the timer's ms wait for the timer to run first.
        native.advanceClock(step, animationFirst);
        if (animationFirst) return true;
        clearTimeout_.call(globalThis, next.engine);
        next.engine = setTimeout_.call(globalThis, next.fire, 0);
        next.hurried = true;
        hurried++;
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
        const count = timers.size + requests + hurried + held + events;
        const advance = advanced < budget && document.readyState === "complete";
        if (requests || hurried || events || (count && !advance)) {
            probe = null;
            return notYet(count);
        }
        if (probe?.done) {
            probe = null;
            if (!count) return 0;
            fastForward(budget, animationEnd);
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
