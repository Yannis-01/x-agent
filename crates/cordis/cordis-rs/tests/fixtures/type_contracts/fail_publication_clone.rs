use cordis_rs::{Service, ServicePublication};
struct Store;
impl Service for Store { const NAME: &'static str = "compile.store"; }
fn invalid(control: ServicePublication<Store>) { let _ = control.clone(); }
fn main() {}
