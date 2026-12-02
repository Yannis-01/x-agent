//! 区分逻辑 Agent、运行实例、输入提交、单次 Run 与 Runtime 的标识。

use crate::ids::id_type;

id_type!(AgentId);
id_type!(AgentInstanceId);
id_type!(SubmissionId);
id_type!(RunId);
id_type!(RuntimeId);
