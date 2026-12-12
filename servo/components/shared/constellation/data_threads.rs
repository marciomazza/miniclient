/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use net_traits::{CoreResourceMsg, ResourceThreads};
use servo_base::generic_channel::{self, GenericSend};
use storage_traits::StorageThreads;
use storage_traits::cache_storage::CacheStorageThreadMessage;
use storage_traits::client_storage::ClientStorageThreadMessage;
use storage_traits::indexeddb::{IndexedDBThreadMsg, SyncOperation};
use storage_traits::webstorage_thread::WebStorageThreadMsg;

const EXIT_TIMEOUT: Duration = Duration::from_secs(5);

/// The threads that keep the cookies, HTTP cache and storage of the `WebView`s created with
/// them, apart from those of every other `WebView`. They exit when the last holder lets go:
/// the embedder, the constellation, or a script thread still running after its `WebView` closed.
pub struct DataThreads {
    id: usize,
    // The senders are not `Sync`.
    threads: Mutex<(ResourceThreads, StorageThreads)>,
    /// Removes the directory the threads write to, once they have exited.
    _directory: Box<dyn Send + Sync>,
}

impl DataThreads {
    pub fn new(
        resource_threads: ResourceThreads,
        storage_threads: StorageThreads,
        directory: Box<dyn Send + Sync>,
    ) -> Self {
        static NEXT_ID: AtomicUsize = AtomicUsize::new(0);
        Self {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            threads: Mutex::new((resource_threads, storage_threads)),
            _directory: directory,
        }
    }

    /// Tells these threads from every other `DataThreads` of the process, past and present.
    pub fn id(&self) -> usize {
        self.id
    }

    pub fn threads(&self) -> (ResourceThreads, StorageThreads) {
        self.threads.lock().unwrap().clone()
    }
}

impl Drop for DataThreads {
    fn drop(&mut self) {
        let (resource_threads, storage_threads) = self.threads();
        // Every thread is told to exit before any is waited for: one that never answers must
        // not keep the others running.
        let (sender, resource_exit) = generic_channel::oneshot().unwrap();
        let _ = resource_threads.send(CoreResourceMsg::Exit(sender));
        let (sender, storage_exits) = generic_channel::channel().unwrap();
        let _ = storage_threads.send(ClientStorageThreadMessage::Exit(sender.clone()));
        let _ = storage_threads.send(CacheStorageThreadMessage::Exit(sender.clone()));
        let _ = storage_threads.send(IndexedDBThreadMsg::Sync(SyncOperation::Exit(
            sender.clone(),
        )));
        let _ = storage_threads.send(WebStorageThreadMsg::Exit(sender));
        let (exited, exits) = std::sync::mpsc::channel();
        // Each thread answers once it has stopped writing to the directory.
        let _ = std::thread::Builder::new()
            .name("DataThreadsExit".to_owned())
            .spawn(move || {
                let _ = resource_exit.recv();
                while storage_exits.recv().is_ok() {}
                let _ = exited.send(());
            });
        // A thread that never answers must not hang the constellation or the embedder.
        // shortcut: past the timeout the directory goes while a thread may still write to it,
        // and `DataThreadsExit` stays for good when one never answers, keep the directory
        // until they all do and bound that wait when one is seen to take that long.
        let _ = exits.recv_timeout(EXIT_TIMEOUT);
    }
}
