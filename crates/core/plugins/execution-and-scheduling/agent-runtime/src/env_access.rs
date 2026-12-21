//! Agent Runtime 读取的环境变量声明。
//!
//! 声明只登记变量名与归属；值仍由环境管理插件按插件身份授予的读取权限提供。

use environment_management_contracts::Field;

environment_management_contracts::declare!(
    crate::PLUGIN_ID,
    Field::new("CODEAGENT_DEBUG_MODEL_CHUNKS"),
);
