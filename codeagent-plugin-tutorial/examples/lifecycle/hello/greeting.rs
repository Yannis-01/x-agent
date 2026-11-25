pub struct GreetingService {
    pub(crate) prefix: String,
}

impl GreetingService {
    pub fn greet(&self, name: &str) -> String {
        format!("{}, {name}!", self.prefix)
    }
}
