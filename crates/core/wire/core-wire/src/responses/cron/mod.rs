#[doc = "CronTaskSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct CronTask {
    pub id: String,
    pub cron: String,
    pub prompt: String,
    #[schemars(transform = crate::openapi_support::without_number_format)]
    #[serde(rename = "createdAt")]
    pub created_at: f64,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub recurring: Option<bool>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub durable: Option<bool>,
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        rename = "lastFiredAt",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub last_fired_at: Option<f64>,
    #[schemars(required)]
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub permanent: Option<bool>,
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        rename = "nextFireAt",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub next_fire_at: Option<f64>,
    #[schemars(required)]
    #[serde(
        rename = "humanSchedule",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub human_schedule: Option<String>,
}

#[doc = "CronTaskArraySchema"]
pub type CronTaskArray = Vec<crate::responses::cron::CronTask>;

#[doc = "CronTaskArraySchema"]
#[derive(schemars::JsonSchema)]
#[schemars(rename = "CronTaskArray", extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
pub struct CronTaskArraySchema(pub CronTaskArray);

#[doc = "CronTaskDeleteResultSchema"]
#[derive(
    schemars::JsonSchema, Clone, Debug, PartialEq, ::serde::Deserialize, ::serde::Serialize,
)]
#[schemars(extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
#[serde(deny_unknown_fields)]
pub struct CronTaskDeleteResult {
    pub id: String,
    pub deleted: bool,
    #[schemars(required, transform = crate::openapi_support::without_number_format)]
    #[serde(
        rename = "nextFireAt",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub next_fire_at: Option<f64>,
    #[schemars(required)]
    #[serde(
        rename = "humanSchedule",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::openapi_support::present"
    )]
    pub human_schedule: Option<String>,
}

#[doc = "GET /cron/tasks (`cron.task.list`). 200 application/json. 定时任务列表"]
pub type CronTaskListResponse200 = crate::responses::cron::CronTaskArray;

#[doc = "POST /cron/tasks (`cron.task.create`). 200 application/json. 创建的定时任务（含计算字段 nextFireAt/humanSchedule）"]
pub type CronTaskCreateResponse200 = crate::responses::cron::CronTask;

#[doc = "DELETE /cron/tasks/{taskId} (`cron.task.delete`). 200 application/json. 删除结果"]
pub type CronTaskDeleteResponse200 = crate::responses::cron::CronTaskDeleteResult;

#[doc = "GET /cron/tasks/{taskId} (`cron.task.get`). 200 application/json. 定时任务详情（含计算字段 nextFireAt/humanSchedule）"]
pub type CronTaskGetResponse200 = crate::responses::cron::CronTask;

#[doc = "PATCH /cron/tasks/{taskId} (`cron.task.update`). 200 application/json. 更新后的定时任务（含新的计算字段）"]
pub type CronTaskUpdateResponse200 = crate::responses::cron::CronTask;
