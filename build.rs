fn main() {
    // cargo test strips DYLD_*; bake libpython's rpath so non-system Python (mise/pyenv/brew) loads.
    pyo3_build_config::add_libpython_rpath_link_args();
}
