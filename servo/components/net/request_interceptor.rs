/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::sync::Arc;

use content_security_policy::Destination;
use embedder_traits::{GenericEmbedderProxy, WebResourceRequest, WebResourceResponseMsg};
use ipc_channel::ipc;
use log::error;
use net_traits::http_status::HttpStatus;
use net_traits::request::{BodyChunkRequest, BodyChunkResponse, Request, RequestBody};
use net_traits::response::{Response, ResponseBody};
use net_traits::{NetworkError, ResourceFetchTimingContainer};

use crate::embedder::NetToEmbedderMsg;
use crate::fetch::methods::CancellationListener;

#[derive(Clone)]
pub struct RequestInterceptor {
    embedder_proxy: GenericEmbedderProxy<NetToEmbedderMsg>,
}

impl RequestInterceptor {
    pub fn new(embedder_proxy: GenericEmbedderProxy<NetToEmbedderMsg>) -> RequestInterceptor {
        RequestInterceptor { embedder_proxy }
    }

    pub(crate) async fn intercept_request(
        &self,
        request: &mut Request,
        response: &mut Option<Response>,
        timing_info: &ResourceFetchTimingContainer,
        cancellation_listener: Arc<CancellationListener>,
    ) {
        let body = match request.body.as_mut().and_then(read_body) {
            Some(Err(BodyErrored)) => {
                *response = Some(Response::network_error(NetworkError::ResourceLoadError(
                    "the request body stream errored".into(),
                )));
                return;
            },
            body => body.and_then(Result::ok),
        };
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        let is_for_main_frame = matches!(request.destination, Destination::Document);
        let web_resource_request = WebResourceRequest {
            method: request.method.clone(),
            url: request.current_url(),
            headers: request.headers.clone(),
            destination: request.destination,
            referrer_url: request.referrer.to_url().cloned(),
            is_for_main_frame,
            is_redirect: request.redirect_count > 0,
            body,
        };

        self.embedder_proxy
            .send(NetToEmbedderMsg::WebResourceRequested(
                request.target_webview_id,
                web_resource_request,
                sender,
            ));

        // TODO: use done_chan and run in CoreResourceThreadPool.
        let mut accumulated_body = Vec::new();
        // Returning drops the receiver, which tells the embedder the load is no longer wanted.
        let cancelled = cancellation_listener.cancellation_notified();
        tokio::pin!(cancelled);
        loop {
            let message = tokio::select! {
                message = receiver.recv() => message,
                _ = &mut cancelled => {
                    *response = Some(Response::network_error(NetworkError::LoadCancelled));
                    break;
                },
            };
            let Some(message) = message else { break };
            match message {
                WebResourceResponseMsg::Start(webresource_response) => {
                    let timing = timing_info.inner().clone();
                    let mut response_override =
                        Response::new(webresource_response.url.into(), timing);
                    response_override.headers = webresource_response.headers;
                    response_override.status = HttpStatus::new(
                        webresource_response.status_code,
                        webresource_response.status_message,
                    );
                    *response = Some(response_override);
                },
                WebResourceResponseMsg::SendBodyData(data) => {
                    accumulated_body.push(data);
                },
                WebResourceResponseMsg::FinishLoad => {
                    if accumulated_body.is_empty() {
                        break;
                    }
                    let Some(response) = response.as_mut() else {
                        error!("Received unexpected FinishLoad message");
                        break;
                    };
                    *response.body.lock() =
                        ResponseBody::Done(accumulated_body.into_iter().flatten().collect());
                    break;
                },
                WebResourceResponseMsg::CancelLoad => {
                    *response = Some(Response::network_error(NetworkError::LoadCancelled));
                    break;
                },
                WebResourceResponseMsg::DoNotIntercept => break,
            }
        }
    }
}

/// Read the whole request body for the embedder, then re-extract an in-memory source so the
/// network fetch can still send it when the load is not intercepted. `None` if the body's
/// stream is gone.
///
/// shortcut: blocks the fetch task, so an abort waits for the stream to end; upgrade if a page
/// streams without end.
/// shortcut: a `ReadableStream` body cannot be re-extracted, so a load the embedder leaves to
/// the network loses it; upgrade if an embedder does that.
fn read_body(body: &mut RequestBody) -> Option<Result<Vec<u8>, BodyErrored>> {
    let (chan, port) = ipc::channel().ok()?;
    let stream = body.clone_stream();
    {
        let mut lock = stream.lock();
        let requester = lock.as_mut()?;
        requester.send(BodyChunkRequest::Connect(chan)).ok()?;
        requester.send(BodyChunkRequest::Chunk).ok()?;
    }
    let mut bytes = Vec::new();
    loop {
        match port.recv().ok()? {
            BodyChunkResponse::Chunk(chunk) => {
                bytes.extend_from_slice(&chunk);
                stream.lock().as_mut()?.send(BodyChunkRequest::Chunk).ok()?;
            },
            BodyChunkResponse::Done => break,
            BodyChunkResponse::Error => return Some(Err(BodyErrored)),
        }
    }
    if !body.source_is_null() {
        body.extract_source();
    }
    Some(Ok(bytes))
}

/// A request body's stream errored while read for the embedder.
struct BodyErrored;
