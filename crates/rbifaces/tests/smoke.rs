//! The generated interfaces build and work end to end (in-process binder).

use rbbinder::{FnService, Parcel, SpIBinder, Status};

fn dummy(d: &str) -> SpIBinder {
    SpIBinder::new_local(FnService { descriptor: d.into(), f: |_: u32, _: &mut Parcel, _: &mut Parcel, _: u32| 0 })
}
use rbifaces::r#gen::android::app::i_application_thread as at;
use rbifaces::r#gen::android::os::i_service_manager::{self as sm, IServiceManager, ServiceManagerProxy, ServiceManagerStub};
use rbifaces::r#gen::android::view::i_window as win;

#[derive(Default)]
struct Sm;

impl IServiceManager for Sm {
    fn get_service(&self, name: &str) -> rbbinder::Result<Option<SpIBinder>> {
        if name == "there" {
            Ok(Some(dummy("x")))
        } else {
            Ok(None)
        }
    }
    fn add_service(&self, name: &str, _service: &SpIBinder, allow_isolated: bool, dump_priority: i32) -> rbbinder::Result<()> {
        if name.is_empty() {
            return Err(Status::illegal_argument("empty name"));
        }
        assert!(allow_isolated);
        assert_eq!(dump_priority, sm::DUMP_FLAG_PRIORITY_DEFAULT);
        Ok(())
    }
    fn list_services(&self, dump_priority: i32) -> rbbinder::Result<Vec<String>> {
        Ok(vec![format!("svc{dump_priority}")])
    }
}

#[test]
fn service_manager_round_trip() {
    let p = ServiceManagerProxy::new(ServiceManagerStub::new(Sm).into_binder());
    assert!(p.get_service("there").unwrap().is_some());
    assert!(p.get_service("nope").unwrap().is_none());
    let b = dummy("y");
    p.add_service("n", &b, true, sm::DUMP_FLAG_PRIORITY_DEFAULT).unwrap();
    assert_eq!(p.add_service("", &b, true, 8), Err(Status::illegal_argument("empty name")));
    assert_eq!(p.list_services(3).unwrap(), vec!["svc3"]);
    assert_eq!(sm::DUMP_FLAG_PRIORITY_ALL, 15);
    assert_eq!(sm::FLAG_IS_LAZY_SERVICE, 1 << 30);
}

#[test]
fn descriptors_and_codes_are_the_android_ones() {
    assert_eq!(sm::DESCRIPTOR, "android.os.IServiceManager");
    assert_eq!(sm::transactions::GET_SERVICE, 1);
    assert_eq!(sm::transactions::CHECK_SERVICE, 3);
    assert_eq!(at::DESCRIPTOR, "android.app.IApplicationThread");
    assert_eq!(win::DESCRIPTOR, "android.view.IWindow");
    // declaration order: the first method of IWindow is executeCommand
    assert_eq!(win::METHODS[0].code, 1);
    assert!(at::METHODS.iter().any(|m| m.oneway), "IApplicationThread is oneway");
    assert!(at::METHODS.iter().filter(|m| m.supported).count() > 10);
}
