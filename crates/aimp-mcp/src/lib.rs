#![recursion_limit = "256"]

pub mod backend;
pub mod server;

pub use backend::{
    default_connection_file_path, load_saved_connection, normalize_kernel_url,
    ConnectionStatusView, ConnectionUpdate, DirectKernelBackend, HttpKernelClient, KernelBackend,
    McpBackendError, McpConnectionConfig, DEFAULT_KERNEL_URL,
};
pub use server::McpServer;
