//! Anonymous link upload of clips to a free host over HTTPS.

mod error;
mod share;

pub use error::CloudError;
pub use share::{Expiry, Progress, ShareHost, ShareHosts, share};
