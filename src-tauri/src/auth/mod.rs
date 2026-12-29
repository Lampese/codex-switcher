//! Authentication module

pub mod oauth_server;
mod persistence;
pub mod recovery;
pub mod storage;
pub mod switcher;
pub mod token_refresh;

#[cfg(test)]
pub(crate) mod test_support;

pub use oauth_server::*;
pub(crate) use persistence::{
    acquire_auth_operation_lock, lock_store, try_lock_store, write_atomic,
};
pub use storage::*;
pub use switcher::*;
pub use token_refresh::*;
