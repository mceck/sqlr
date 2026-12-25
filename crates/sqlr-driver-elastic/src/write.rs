//! Write responses as counts, and document edits by `_index` + `_id`.

use serde_json::{Value as Json, json};
use sqlr_core::{DocExecution, DocTarget, DocValue, DriverError, ErrorKind};

use crate::client::{Body, segment};
use crate::errors::{by_query_failure, error_parts};
use crate::query::{doc_to_json, json_to_doc};

/// Search-hit metadata that is not part of a document's source.
const META: &[&str] = &[
    "_index",
    "_id",
    "_score",
    "_routing",
    "_version",
    "_seq_no",
    "_primary_term",
    "_ignored",
];

#[derive(Default)]
struct Counts {
    matched: u64,
    modified: u64,
    inserted: u64,
    deleted: u64,
    ids: Vec<DocValue>,
}

impl Counts {
    /// Counts one `result` (`created`, `updated`, `deleted`, `noop`, `not_found`).
    fn add(&mut self, result: &str, id: &Json) {
        match result {
            "created" => self.inserted += 1,
            "updated" => {
                self.matched += 1;
                self.modified += 1;
            }
            "deleted" => self.deleted += 1,
            "noop" => self.matched += 1,
            _ => return,
        }
        if !id.is_null() {
            self.ids.push(json_to_doc(id));
        }
    }

    fn done(self) -> DocExecution {
        DocExecution::Written {
            matched: self.matched,
            modified: self.modified,
            inserted: self.inserted,
            deleted: self.deleted,
            ids: self.ids,
        }
    }
}

/// The counts of a document, `_bulk` or `_…_by_query` response; `None` for other responses.
pub(crate) fn written_of(resp: &Json) -> Result<Option<DocExecution>, DriverError> {
    let mut c = Counts::default();
    if let (Some(result), Some(_)) = (resp["result"].as_str(), resp.get("_id")) {
        c.add(result, &resp["_id"]);
        return Ok(Some(c.done()));
    }
    if let (Some(items), Some(errors)) = (resp["items"].as_array(), resp["errors"].as_bool()) {
        if errors {
            let failed: Vec<&Json> = items
                .iter()
                .filter_map(|i| i.as_object()?.values().next())
                .filter(|op| op.get("error").is_some())
                .collect();
            let Some(first) = failed.first() else {
                return Err(DriverError::new(
                    ErrorKind::Protocol,
                    "the bulk reply reports errors but no item failed; check the index",
                ));
            };
            let (ty, reason) = error_parts(first);
            return Err(DriverError::new(
                ErrorKind::Other,
                format!(
                    "{} of {} bulk items failed{}; the first: {}: {}",
                    failed.len(),
                    items.len(),
                    match items.len() - failed.len() {
                        0 => String::new(),
                        1 => " (the other one was applied)".into(),
                        n => format!(" (the other {n} were applied)"),
                    },
                    ty.unwrap_or_default(),
                    reason.unwrap_or_default()
                ),
            ));
        }
        for item in items {
            if let Some(op) = item.as_object().and_then(|o| o.values().next()) {
                c.add(op["result"].as_str().unwrap_or(""), &op["_id"]);
            }
        }
        return Ok(Some(c.done()));
    }
    if resp.get("batches").is_some() && resp.get("total").is_some() {
        if let Some(e) = by_query_failure(resp) {
            return Err(e);
        }
        let n = |k: &str| resp[k].as_u64().unwrap_or(0);
        if resp.get("canceled").is_some() {
            return Err(DriverError::new(
                ErrorKind::Other,
                format!(
                    "Stopped after {} of {} documents: what was already written stays",
                    n("updated") + n("created") + n("deleted"),
                    n("total")
                ),
            ));
        }
        return Ok(Some(DocExecution::Written {
            matched: n("total"),
            modified: n("updated"),
            inserted: n("created"),
            deleted: n("deleted"),
            ids: Vec::new(),
        }));
    }
    Ok(None)
}

/// A document id as the string Elasticsearch uses.
fn id_text(id: &DocValue) -> Result<String, DriverError> {
    match id {
        DocValue::String(s) => Ok(s.clone()),
        DocValue::Int32(i) => Ok(i.to_string()),
        DocValue::Int64(i) => Ok(i.to_string()),
        other => Err(DriverError::new(
            ErrorKind::Syntax,
            format!("a document id must be a string, not {}", other.type_name()),
        )),
    }
}

/// The source of `doc`: its fields without the hit metadata.
fn source(doc: &DocValue) -> Result<Json, DriverError> {
    let DocValue::Document(fields) = doc else {
        return Err(DriverError::new(
            ErrorKind::Syntax,
            format!("expected a document, not {}", doc.type_name()),
        ));
    };
    let kept: Vec<(String, DocValue)> = fields
        .iter()
        .filter(|(k, _)| !META.contains(&k.as_str()))
        .cloned()
        .collect();
    Ok(doc_to_json(&DocValue::Document(kept)))
}

fn doc_path(target: &DocTarget, id: &DocValue) -> Result<String, DriverError> {
    Ok(format!(
        "/{}/_doc/{}",
        segment(&target.collection),
        segment(&id_text(id)?)
    ))
}

/// Refuses to save under `id` a text that names another document: its `_id` is not part of
/// the source, so it would be lost without a word.
fn same_id(id: &DocValue, doc: &DocValue) -> Result<(), DriverError> {
    match doc.get("_id") {
        Some(typed) if id_text(typed)? != id_text(id)? => Err(DriverError::new(
            ErrorKind::Unsupported,
            "The _id of a document cannot be changed: insert a new document with it instead",
        )),
        _ => Ok(()),
    }
}

/// A save refused because the stored document is no longer the one that was edited.
fn changed_meanwhile() -> DriverError {
    DriverError::new(
        ErrorKind::Other,
        "Someone else changed this document after it was read. Nothing was saved: run the \
         request again to see the new version",
    )
}

impl crate::EsConnection {
    /// The stored document at `base`, with its routing when it was indexed under one.
    async fn read(
        &self,
        target: &DocTarget,
        id: &DocValue,
        base: &str,
    ) -> Result<Option<(Option<String>, Json)>, DriverError> {
        let resp = self.client.send("GET", base, Body::None, None).await?;
        if resp.status != 404 {
            return Ok(Some((None, resp.into_result()?)));
        }
        let Some(routing) = self.routing(target, id).await? else {
            return Ok(None);
        };
        let path = format!("{base}?routing={}", segment(&routing));
        let resp = self.client.send("GET", &path, Body::None, None).await?;
        if resp.status == 404 {
            return Ok(None);
        }
        Ok(Some((Some(routing), resp.into_result()?)))
    }

    /// The routing the document `id` was indexed under: without it, a request by id looks
    /// in the wrong shard. `None` when there is no such document, or more than one.
    async fn routing(
        &self,
        target: &DocTarget,
        id: &DocValue,
    ) -> Result<Option<String>, DriverError> {
        let query = json!({
            "query": { "ids": { "values": [id_text(id)?] } },
            "_source": false,
            "size": 2,
        });
        let path = format!("/{}/_search", segment(&target.collection));
        let resp = self
            .client
            .send("POST", &path, Body::Json(query), None)
            .await?;
        if resp.status == 404 {
            return Ok(None);
        }
        let found = resp.into_result()?;
        Ok(match found["hits"]["hits"].as_array().map(Vec::as_slice) {
            Some([one]) => one["_routing"].as_str().map(String::from),
            _ => None,
        })
    }

    /// Replaces document `id` of `target`, only when it exists and (with `read`, the
    /// document as it was read) nobody changed it since; the number replaced.
    pub(crate) async fn replace(
        &self,
        target: &DocTarget,
        id: &DocValue,
        read: Option<&DocValue>,
        doc: &DocValue,
    ) -> Result<u64, DriverError> {
        same_id(id, doc)?;
        let base = doc_path(target, id)?;
        let Some((routing, old)) = self.read(target, id, &base).await? else {
            return Ok(0);
        };
        if !old["_source"].is_object() {
            return Err(DriverError::new(
                ErrorKind::Unsupported,
                "This index does not keep the source of its documents, so they cannot be edited",
            ));
        }
        let new = source(doc)?;
        if let Some(read) = read
            && source(read)? != source(&json_to_doc(&old["_source"]))?
        {
            return Err(changed_meanwhile());
        }
        // The version just read: nobody writes between that read and this one, and a backing
        // index of a data stream takes no write without it.
        let mut path = format!(
            "{base}?refresh=wait_for&if_seq_no={}&if_primary_term={}",
            old["_seq_no"], old["_primary_term"]
        );
        if let Some(routing) = routing {
            path.push_str(&format!("&routing={}", segment(&routing)));
        }
        let resp = self
            .client
            .send("PUT", &path, Body::Json(new), None)
            .await?;
        if resp.status == 409 {
            return Err(changed_meanwhile());
        }
        let resp = resp.into_result()?;
        Ok(u64::from(matches!(
            resp["result"].as_str(),
            Some("updated" | "created" | "noop")
        )))
    }

    /// Indexes `doc` (under its `_id` when it has one); returns the `_id`.
    pub(crate) async fn insert(
        &self,
        target: &DocTarget,
        doc: &DocValue,
    ) -> Result<DocValue, DriverError> {
        let index = segment(&target.collection);
        let path = match doc.get("_id") {
            Some(id) => format!(
                "/{index}/_create/{}?refresh=wait_for",
                segment(&id_text(id)?)
            ),
            None => format!("/{index}/_doc?refresh=wait_for"),
        };
        let resp = self
            .client
            .ok(
                if doc.get("_id").is_some() {
                    "PUT"
                } else {
                    "POST"
                },
                &path,
                Body::Json(source(doc)?),
            )
            .await?;
        Ok(json_to_doc(&resp["_id"]))
    }

    /// Deletes document `id`; the number deleted.
    pub(crate) async fn delete(
        &self,
        target: &DocTarget,
        id: &DocValue,
    ) -> Result<u64, DriverError> {
        let mut path = format!("{}?refresh=wait_for", doc_path(target, id)?);
        let mut resp = self.client.send("DELETE", &path, Body::None, None).await?;
        if resp.status == 404 {
            let Some(routing) = self.routing(target, id).await? else {
                return Ok(0);
            };
            path.push_str(&format!("&routing={}", segment(&routing)));
            resp = self.client.send("DELETE", &path, Body::None, None).await?;
        }
        if resp.status == 404 {
            return Ok(0);
        }
        let json = resp.into_result()?;
        Ok(u64::from(json["result"].as_str() == Some("deleted")))
    }

    /// The mappings and settings of each index `target` names.
    pub(crate) async fn mappings(&self, target: &DocTarget) -> Result<Vec<DocValue>, DriverError> {
        let index = segment(&target.collection);
        let mappings = self
            .client
            .ok("GET", &format!("/{index}/_mapping"), Body::None)
            .await?;
        let settings = self
            .client
            .ok("GET", &format!("/{index}/_settings"), Body::None)
            .await?;
        let Json::Object(by_index) = &mappings else {
            return Ok(Vec::new());
        };
        Ok(by_index
            .iter()
            .map(|(name, m)| {
                json_to_doc(&json!({
                    "name": name,
                    "mappings": m["mappings"],
                    "settings": settings[name]["settings"],
                }))
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counts(resp: &Json) -> (u64, u64, u64, u64, Vec<DocValue>) {
        match written_of(resp).unwrap() {
            Some(DocExecution::Written {
                matched,
                modified,
                inserted,
                deleted,
                ids,
            }) => (matched, modified, inserted, deleted, ids),
            _ => panic!("no counts"),
        }
    }

    #[test]
    fn a_document_keeps_its_id() {
        let doc = |id: DocValue| DocValue::Document(vec![("_id".into(), id)]);
        let one = DocValue::String("1".into());
        assert!(same_id(&one, &doc(one.clone())).is_ok());
        assert!(same_id(&one, &doc(DocValue::Int32(1))).is_ok());
        assert!(same_id(&one, &DocValue::Document(Vec::new())).is_ok());
        assert!(same_id(&one, &doc(DocValue::String("2".into()))).is_err());
    }

    #[test]
    fn a_partly_done_write_says_what_was_written() {
        let fails = |resp: &Json| written_of(resp).err().expect("an error").message;
        let error = json!({"type": "t", "reason": "r"});
        let items = json!({"errors": true, "items": [
            {"index": {"_id": "1", "result": "created"}},
            {"index": {"_id": "2", "error": error}},
            {"delete": {"_id": "3", "result": "deleted"}}]});
        assert_eq!(
            fails(&items),
            "1 of 3 bulk items failed (the other 2 were applied); the first: t: r"
        );
        let stopped = json!({"total": 900, "updated": 200, "batches": 1, "failures": [],
            "canceled": "by user request"});
        assert_eq!(
            fails(&stopped),
            "Stopped after 200 of 900 documents: what was already written stays"
        );
    }

    #[test]
    fn write_responses() {
        assert_eq!(
            counts(&json!({"_index": "i", "_id": "1", "result": "created"})),
            (0, 0, 1, 0, vec![DocValue::String("1".into())])
        );
        let bulk = json!({"errors": false, "items": [
            {"index": {"_id": "1", "result": "created"}},
            {"update": {"_id": "2", "result": "updated"}},
            {"delete": {"_id": "3", "result": "deleted"}}]});
        let c = counts(&bulk);
        assert_eq!((c.0, c.1, c.2, c.3), (1, 1, 1, 1));
        let bad = json!({"errors": true, "items": [{"index": {"_id": "1", "error": {"type": "mapper_parsing_exception", "reason": "bad"}}}]});
        assert!(written_of(&bad).err().unwrap().message.contains("1 of 1"));
        let dbq =
            json!({"took": 1, "total": 5, "deleted": 5, "batches": 1, "updated": 0, "created": 0});
        assert_eq!(counts(&dbq).3, 5);
        assert!(
            written_of(&json!({"acknowledged": true}))
                .unwrap()
                .is_none()
        );
        // `errors: true` without a failed item is inconsistent: an error, not a panic.
        let odd = json!({"errors": true, "items": [{"index": {"_id": "1", "result": "created"}}]});
        let e = written_of(&odd).err().expect("an error");
        assert!(e.message.contains("bulk"), "{}", e.message);
        assert!(written_of(&json!({"errors": true, "items": []})).is_err());
    }

    #[test]
    fn by_query_failures_are_errors_not_counts() {
        // `_update_by_query`, `_delete_by_query` and `_reindex` report partial
        // failures in `failures`; the counts must not hide them.
        let resp = json!({
            "took": 1,
            "total": 3,
            "updated": 2,
            "deleted": 0,
            "batches": 1,
            "failures": [{
                "index": "i",
                "id": "1",
                "cause": {"type": "mapper_parsing_exception", "reason": "failed to parse"},
                "status": 400
            }]
        });
        let Err(e) = written_of(&resp) else {
            panic!("a partial failure must be an error");
        };
        assert!(
            e.message.contains("mapper_parsing_exception"),
            "{}",
            e.message
        );
        assert!(e.message.contains("1 of 3"), "{}", e.message);
        // An empty failures list is a successful by-query response.
        let ok = json!({"total": 1, "updated": 1, "batches": 1, "failures": []});
        assert!(written_of(&ok).unwrap().is_some());
    }

    #[test]
    fn source_drops_metadata() {
        let d = DocValue::Document(vec![
            ("_index".into(), DocValue::String("i".into())),
            ("_id".into(), DocValue::String("1".into())),
            ("a".into(), DocValue::Int32(1)),
        ]);
        assert_eq!(source(&d).unwrap(), json!({"a": 1}));
    }
}
