/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::sync::Arc;

use crossbeam_channel::Sender;
use embedder_traits::GenericEmbedderProxy;
use net::embedder::NetToEmbedderMsg;
use net::protocols::ProtocolRegistry;
use net::resource_thread::new_core_resource_thread;
use net_traits::ResourceThreads;
use profile_traits::{mem, time};
use servo_base::generic_channel;
use servo_config::opts;
use servo_constellation_traits::DataThreads;
use storage::{DataDirectory, new_private_storage_threads};

#[cfg(feature = "devtools")]
type DevtoolsMessage = devtools_traits::DevtoolsControlMsg;
#[cfg(not(feature = "devtools"))]
type DevtoolsMessage = ();

/// What every [`DataThreads`] of a `Servo` shares with its public threads.
pub(crate) struct DataThreadsFactory {
    pub(crate) devtools_sender: Option<Sender<DevtoolsMessage>>,
    pub(crate) time_profiler_chan: time::ProfilerChan,
    pub(crate) embedder_proxy: GenericEmbedderProxy<NetToEmbedderMsg>,
    pub(crate) protocols: Arc<ProtocolRegistry>,
}

impl DataThreadsFactory {
    pub(crate) fn create(&self) -> Arc<DataThreads> {
        let opts = opts::get();
        // Exiting writes the cookie jar here and IndexedDB keeps its databases here.
        let directory = DataDirectory::temporary_with_fallback(opts.cache_directory.as_deref());
        // A second memory reporter of the same fixed name panics the memory profiler.
        // shortcut: these threads report to a closed channel and are missing from memory
        // reports, name their reporters apart when their memory has to show up there.
        let (sender, _) = generic_channel::channel().unwrap();
        let mem_profiler_chan = mem::ProfilerChan(sender);
        // The private half of a resource thread keeps its HTTP cache in memory.
        // shortcut: `opts.certificate_path` is not applied, load it when a `WebView` with
        // data threads of its own has to reach a server with a private CA.
        let (_, resource_thread) = new_core_resource_thread(
            self.devtools_sender.clone(),
            self.time_profiler_chan.clone(),
            mem_profiler_chan.clone(),
            self.embedder_proxy.clone(),
            directory.path(),
            directory.path(),
            Default::default(),
            opts.ignore_certificate_errors,
            self.protocols.clone(),
        );
        let storage_threads = new_private_storage_threads(mem_profiler_chan, &directory);
        Arc::new(DataThreads::new(
            ResourceThreads::new(resource_thread),
            storage_threads,
            Box::new(directory),
        ))
    }
}
