use super::*;
use crate::test_subprocess as subprocess;
struct Reentrant(std::sync::Weak<ServiceSet>);
impl Service for Reentrant {
    const NAME: &'static str = "reentrant";
}
impl Drop for Reentrant {
    fn drop(&mut self) {
        if let Some(request) = self.0.upgrade() {
            assert!(request.value::<Self>().unwrap().is_none());
        }
    }
}
#[test]
fn replacing_a_set_value_drops_the_old_value_outside_the_request_mutex() {
    const MARKER: &str = "CORDIS_SET_DROP_CHILD";
    if std::env::var_os(MARKER).is_none() {
        subprocess::run(
            "service::control::tests::replacing_a_set_value_drops_the_old_value_outside_the_request_mutex",
            MARKER,
        );
        return;
    }
    println!("CORDIS_SUBPROCESS_EXECUTED");
    let executor = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let runtime = crate::Runtime::new(executor.handle().clone());
    let request = Arc::new(ServiceSet {
        context: runtime.context(),
        name: Reentrant::NAME,
        service: TypeId::of::<Reentrant>(),
        value: Default::default(),
        next: None,
    });
    request
        .replace(Some(Arc::new(Reentrant(Arc::downgrade(&request)))))
        .unwrap();
    request.replace::<Reentrant>(None).unwrap();
}
