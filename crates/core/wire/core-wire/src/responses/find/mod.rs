#[doc = "SearchFilePathArraySchema"]
pub type SearchFilePathArray = Vec<String>;

#[doc = "SearchFilePathArraySchema"]
#[derive(schemars::JsonSchema)]
#[schemars(rename = "SearchFilePathArray", extend("$schema" = "https://json-schema.org/draft/2020-12/schema"))]
pub struct SearchFilePathArraySchema(pub SearchFilePathArray);

#[doc = "GET /find/file (`find.files`). 200 application/json. File search matches"]
pub type FindFilesResponse200 = crate::responses::find::SearchFilePathArray;
