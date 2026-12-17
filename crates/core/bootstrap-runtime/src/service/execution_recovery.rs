//! Host-facing recovery entry points. The journal itself lives in the recovery
//! crate; this module only re-exports it and keeps the HTTP work-item adapter.
pub(crate) use core_bootstrap_recovery::{
    Journal,
    journal::{DeviceAdmission, with_device_admission},
};

pub(in crate::service) mod work_items;

#[cfg(test)]
#[path = "../../tests/unit/service/execution_recovery_device.rs"]
mod device_tests;
#[cfg(test)]
#[path = "../../tests/unit/service/execution_recovery_local.rs"]
mod local_tests;
