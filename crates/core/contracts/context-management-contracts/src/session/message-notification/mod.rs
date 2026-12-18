//! `message/created` 的伴生通知载荷：同一条消息投影成多条对外 wire 帧时，
//! 每条帧一条伴生事件，载荷只带该帧所需的最小事实。

pub mod events;
