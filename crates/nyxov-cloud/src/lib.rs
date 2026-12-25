//! Link upload of clips to a free host over HTTPS: anonymous, or with the
//! Streamable account of the user.

mod error;
mod share;

pub use error::CloudError;
pub use share::{Expiry, Login, Progress, ShareHost, ShareHosts, check_login, share};
