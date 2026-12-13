/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Parsed external modules, shared by every script thread: a module that every page loads is
//! parsed once per process and only instantiated afterwards. A stencil belongs to no JS runtime;
//! SpiderMonkey refcounts it atomically and instantiation only reads it.

use std::collections::HashMap;
use std::ffi::{CStr, c_void};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ptr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex};

use js::context::JSContext;
use js::jsapi::mozilla::Utf8Unit;
use js::jsapi::{
    InstantiateOptions, JSObject, SizeOfStencil, SourceText, StencilAddRef, already_AddRefed,
};
use js::rust::wrappers2::{CompileModuleScriptToStencil, InstantiateModuleStencil};
use js::rust::{CompileOptionsWrapper, Stencil};

/// What tells one external module compile from another. The other compile options come from
/// the process prefs and realm options, the same for every page while no debugger observes
/// asm.js or wasm, which needs devtools.
#[derive(Hash, PartialEq)]
pub(crate) struct ModuleKey<'a> {
    pub(crate) url: &'a str,
    pub(crate) line_number: u32,
    pub(crate) introduction_type: Option<&'static CStr>,
    pub(crate) source: &'a str,
}

impl ModuleKey<'_> {
    fn digest(&self) -> u64 {
        let mut hasher = DefaultHasher::new();
        self.hash(&mut hasher);
        hasher.finish()
    }
}

struct CachedStencil {
    url: String,
    line_number: u32,
    introduction_type: Option<&'static CStr>,
    // Compared on a hit as well: two keys may share a digest.
    source: String,
    stencil: Stencil,
    bytes: usize,
    last_used: u64,
}

impl CachedStencil {
    fn key(&self) -> ModuleKey<'_> {
        ModuleKey {
            url: &self.url,
            line_number: self.line_number,
            introduction_type: self.introduction_type,
            source: &self.source,
        }
    }
}

#[derive(Default)]
struct ModuleStencils {
    entries: HashMap<u64, CachedStencil>,
    bytes: usize,
    clock: u64,
}

static MODULE_STENCILS: LazyLock<Mutex<ModuleStencils>> = LazyLock::new(Default::default);

/// Memory the cache may hold; the least recently used modules go first beyond it.
static MAX_BYTES: AtomicUsize = AtomicUsize::new(64 << 20);

static PARSES: AtomicUsize = AtomicUsize::new(0);

/// How many external modules this process has parsed: one per cache miss.
pub fn parses() -> usize {
    PARSES.load(Ordering::Relaxed)
}

/// Lowers the memory bound, so tests can reach it with a few small modules.
pub fn set_max_bytes(bytes: usize) {
    MAX_BYTES.store(bytes, Ordering::Relaxed);
}

pub(crate) fn clear() {
    *MODULE_STENCILS.lock().unwrap() = ModuleStencils::default();
}

/// SpiderMonkey allocates with the system malloc, whatever Rust's allocator is.
#[expect(unsafe_code)]
unsafe extern "C" fn malloc_size_of(ptr: *const c_void) -> usize {
    #[cfg(target_vendor = "apple")]
    unsafe {
        libc::malloc_size(ptr)
    }
    #[cfg(not(target_vendor = "apple"))]
    unsafe {
        libc::malloc_usable_size(ptr as *mut _)
    }
}

/// Another owner of `stencil`: `Stencil` has no `Clone`, so the refcount goes up by hand.
#[expect(unsafe_code)]
fn share(stencil: &Stencil) -> Stencil {
    unsafe {
        StencilAddRef(**stencil);
        Stencil::from_raw(already_AddRefed {
            _phantom_0: Default::default(),
            mRawPtr: **stencil,
        })
    }
}

impl ModuleStencils {
    fn get(&mut self, digest: u64, key: &ModuleKey) -> Option<Stencil> {
        let entry = self
            .entries
            .get_mut(&digest)
            .filter(|entry| entry.key() == *key)?;
        self.clock += 1;
        entry.last_used = self.clock;
        Some(share(&entry.stencil))
    }

    #[expect(unsafe_code)]
    fn insert(&mut self, digest: u64, key: ModuleKey, stencil: Stencil) {
        // The source is held twice: by the stencil's ScriptSource and by the entry.
        let bytes = unsafe { SizeOfStencil(*stencil, Some(malloc_size_of)) } + 2 * key.source.len();
        let max_bytes = MAX_BYTES.load(Ordering::Relaxed);
        if bytes > max_bytes || self.entries.contains_key(&digest) {
            return;
        }
        // shortcut: O(n) scan per eviction, fine for the hundreds of modules a suite loads; a
        // linked LRU if a process caches thousands.
        while self.bytes + bytes > max_bytes {
            let oldest = *self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .unwrap()
                .0;
            self.bytes -= self.entries.remove(&oldest).unwrap().bytes;
        }
        self.clock += 1;
        self.bytes += bytes;
        let entry = CachedStencil {
            url: key.url.to_owned(),
            line_number: key.line_number,
            introduction_type: key.introduction_type,
            source: key.source.to_owned(),
            stencil,
            bytes,
            last_used: self.clock,
        };
        self.entries.insert(digest, entry);
    }
}

/// `CompileModule1` through the cache. Returns null with a pending exception when the source
/// does not parse; failures are not cached.
#[expect(unsafe_code)]
pub(crate) unsafe fn compile_module(
    cx: &mut JSContext,
    options: &CompileOptionsWrapper,
    key: ModuleKey,
    source: &mut SourceText<Utf8Unit>,
) -> *mut JSObject {
    // `InstantiateOptions(const ReadOnlyCompileOptions&)`, which the bindings do not expose.
    let base = unsafe { &(*options.ptr)._base };
    let instantiate = InstantiateOptions {
        skipFilenameValidation: base.skipFilenameValidation_,
        hideScriptFromDebugger: base.hideScriptFromDebugger_,
        deferDebugMetadata: base.deferDebugMetadata_,
        eagerDelazificationStrategy_: base.eagerDelazificationStrategy_,
        eagerBaselineStrategy_: base.eagerBaselineStrategy_,
    };
    let digest = key.digest();
    let cached = MODULE_STENCILS.lock().unwrap().get(digest, &key);
    if let Some(stencil) = cached {
        return unsafe { InstantiateModuleStencil(cx, &instantiate, *stencil, ptr::null_mut()) };
    }

    // Parsed without the lock: threads racing on one module may both parse it, but none waits
    // for another's parse.
    PARSES.fetch_add(1, Ordering::Relaxed);
    let stencil =
        unsafe { Stencil::from_raw(CompileModuleScriptToStencil(cx, options.ptr, source)) };
    if stencil.is_null() {
        return ptr::null_mut();
    }
    // Instantiated before it is shared: the first instantiation queues the source's compression
    // and marks it in a plain bool. Two threads doing that at once could both queue it, and the
    // second compression of one source crashes.
    let module = unsafe { InstantiateModuleStencil(cx, &instantiate, *stencil, ptr::null_mut()) };
    if !module.is_null() {
        MODULE_STENCILS.lock().unwrap().insert(digest, key, stencil);
    }
    module
}
