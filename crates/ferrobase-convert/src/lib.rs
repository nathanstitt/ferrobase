//! The document converter of Ferrobase. One conversion runs in a worker process of its own; the service and the
//! worker talk through the pipe frames of [`frame`] and the messages of [`request`].
pub mod frame;
pub mod model_depth;
mod private_temp;
pub mod read_limit;
pub mod request;
pub mod sandbox;
pub mod service;
pub mod worker;
