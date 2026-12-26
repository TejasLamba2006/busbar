//! Browser profile discovery and cookie extraction helpers.

pub mod cookies;
pub mod deepseek;
mod keyring;
pub mod localstorage;
pub mod login;

#[cfg(test)]
mod tests;
