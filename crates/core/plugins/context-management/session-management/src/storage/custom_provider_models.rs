use crate::storage::SqliteStore;
use core_contracts::{CachedCustomModelList, CustomModelCache};
use rusqlite::{OptionalExtension, params};
use std::io;

impl CustomModelCache for SqliteStore {
    fn load(&self, cache_key: &str) -> io::Result<Option<CachedCustomModelList>> {
        self.with_read_connection(|db| {
            Ok(db.query_row(
                "SELECT models, fetched_at FROM custom_provider_models_cache WHERE cache_key = ?1",
                [cache_key],
                |row| {
                    Ok(CachedCustomModelList {
                        models: row.get(0)?,
                        fetched_at: row.get(1)?,
                    })
                },
            )
            .optional()?)
        })
        .map_err(io::Error::other)
    }

    fn save(
        &self,
        cache_key: &str,
        entry: &CachedCustomModelList,
        oldest_fetched_at: &str,
    ) -> io::Result<()> {
        self.with_immediate_write_transaction(|db| {
            db.execute(
                "DELETE FROM custom_provider_models_cache
                 WHERE julianday(fetched_at) <= julianday(?1)",
                [oldest_fetched_at],
            )?;
            db.execute(
                "INSERT INTO custom_provider_models_cache (cache_key, models, fetched_at)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(cache_key) DO UPDATE SET
                     models = excluded.models, fetched_at = excluded.fetched_at",
                params![cache_key, entry.models, entry.fetched_at],
            )?;
            Ok(())
        })
        .map_err(io::Error::other)
    }
}
