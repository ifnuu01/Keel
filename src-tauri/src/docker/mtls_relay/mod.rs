mod daemon;
mod pki;
mod proxy;
#[cfg(test)]
mod tests;

pub use daemon::{
    build_db_mtls_relay_script, build_docker_mtls_relay_script, build_single_line_wsl_sh_wrapper,
    dial_or_recover_mtls, start_db_mtls_relay, DockerMtlsRelayManager, PersistentMtlsRelayHandle,
    WSL_RELAY_DIR,
};
pub use pki::{MtlsMaterial, MtlsRelayEndpoint, MTLS_DIAL_TIMEOUT};
pub use proxy::{
    classify_initial_http_bytes, proxy_bidirectional, proxy_http_stdio_fallback,
    proxy_http_stream_with_head_guard, proxy_raw_stdio_child, read_and_validate_http_head,
    reap_child_bounded, UpstreamHeadVerdict, CHILD_REAP_TIMEOUT,
};
