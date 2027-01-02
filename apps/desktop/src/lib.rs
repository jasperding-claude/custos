pub mod install;
pub mod service;
pub mod streams;

#[cfg(test)]
mod tests;

mod desktop;
pub use desktop::run;
