//! Anonymous link upload of clips to Litterbox, Catbox or Gofile over HTTPS.

mod error;
mod share;

pub use error::CloudError;
pub use share::{Expiry, Progress, ShareHost, ShareHosts, share};
