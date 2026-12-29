use serde::Serialize;

#[derive(Clone, Debug, Serialize)]
pub struct SearchResult {
    pub name: String,
    pub id: String,
    pub r#type: String,
}
