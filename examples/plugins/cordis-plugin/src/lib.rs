mod plugin;
pub use plugin::{Greeting, GreetingConfig};
pub fn plugin() -> Greeting {
    Greeting
}
