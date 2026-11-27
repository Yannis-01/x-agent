//! 公开的事件投递观测只包含传输级聚合。

use serde::{Deserialize, Deserializer, Serialize, de::Error};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct EventDeliveryObservation {
    pub sse: EventDeliveryTransportObservation,
    pub native_websocket: EventDeliveryTransportObservation,
    pub browser_websocket: EventDeliveryTransportObservation,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct EventDeliveryTransportObservation {
    pub active_connections: u64,
    /// 本次取得有效持久位置的连接数。其余活动连接未计入积压。
    pub sampled_connections: u64,
    /// 按连接累计的未投递持久事实。同一事实可能在不同连接上分别待发。
    pub pending_durable_events: u64,
    pub max_pending_durable_events: u64,
}

impl EventDeliveryTransportObservation {
    fn validates_counts(&self) -> bool {
        self.sampled_connections <= self.active_connections
            && self.max_pending_durable_events <= self.pending_durable_events
            && self.pending_durable_events
                <= self
                    .max_pending_durable_events
                    .saturating_mul(self.sampled_connections)
    }
}

pub(super) fn deserialize_optional<'de, D: Deserializer<'de>>(
    value: D,
) -> Result<Option<EventDeliveryObservation>, D::Error> {
    // 字段缺省表示无观测。字段存在时，零样本仍有明确读数。
    let delivery = EventDeliveryObservation::deserialize(value)?;
    if [
        &delivery.sse,
        &delivery.native_websocket,
        &delivery.browser_websocket,
    ]
    .into_iter()
    .all(EventDeliveryTransportObservation::validates_counts)
    {
        Ok(Some(delivery))
    } else {
        Err(D::Error::custom("inconsistent event delivery counters"))
    }
}
