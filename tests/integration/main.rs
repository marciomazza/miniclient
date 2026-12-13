//! Every integration test in one binary, so the whole runtime is linked once and not per file.

mod browser_cookies;
mod browser_htmx;
mod browser_input;
mod browser_isolation;
mod browser_navigation;
mod browser_queries;
mod browser_resource_fetch;
mod common;
mod crate_eval;
mod fetch;
mod fetch_modes;
mod formdata;
mod htmx_vendor;
mod module_stencils;
mod multipart;
mod prop_fetch;
mod resource_mounts;
mod selectors;
mod servo_workarounds;
mod settle_animations;
mod settle_clock;
mod third_party_notice;
