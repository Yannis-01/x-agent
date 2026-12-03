use std::{
    collections::HashSet,
    panic::{AssertUnwindSafe, catch_unwind},
};

use rusqlite::{Connection, OptionalExtension, params};
use storage_contracts::storage::*;

use super::{
    db_error, invalid,
    query::{self, ident, sql_type},
};

pub(super) fn run<T>(
    db: &Connection,
    action: impl FnOnce(&Connection) -> Result<T, StorageError>,
) -> Result<T, StorageError> {
    db.execute_batch("BEGIN IMMEDIATE")
        .map_err(|error| db_error(StorageStage::Begin, error))?;
    match action(db) {
        Ok(value) => match db.execute_batch("COMMIT") {
            Ok(()) if db.is_autocommit() => Ok(value),
            result => {
                let source = match result {
                    Ok(()) => invalid("SQLite is still in a transaction"),
                    Err(error) => db_error(StorageStage::Commit, error),
                };
                let recovery = if db.is_autocommit() {
                    None
                } else {
                    rollback(db).err()
                };
                match (recovery, source) {
                    // 锁竞争使提交失败，且随后的事务回滚已确认时，本批写入
                    // 确定没有生效，连接状态也是明确的，不应隔离后续借用。
                    (None, StorageError::ResourceBusy) => Err(StorageError::ResourceBusy),
                    (recovery, source) => Err(unknown(StorageStage::Commit, source, recovery)),
                }
            }
        },
        Err(source) => match rollback(db) {
            Ok(()) => Err(source),
            Err(error) => Err(unknown(StorageStage::Rollback, source, Some(error))),
        },
    }
}

#[cfg(test)]
#[path = "../../tests/unit/db/stages.rs"]
mod tests;

fn rollback(db: &Connection) -> Result<(), StorageError> {
    if !db.is_autocommit() {
        db.execute_batch("ROLLBACK")
            .map_err(|error| db_error(StorageStage::Rollback, error))?;
    }
    if !db.is_autocommit() {
        return Err(invalid("SQLite rollback did not end the transaction"));
    }
    Ok(())
}

fn unknown(
    stage: StorageStage,
    source: StorageError,
    recovery: Option<StorageError>,
) -> StorageError {
    StorageError::UnknownState {
        stage,
        source: Box::new(source),
        recovery: recovery.map(|error| Box::new(error) as Box<_>),
    }
}

pub(super) fn ensure_schema(
    db: &Connection,
    schema: &DbSchema,
    max_items: usize,
) -> Result<(), StorageError> {
    if schema.tables.is_empty() {
        return Err(invalid("at least one table is required"));
    }
    let mut remaining = max_items;
    let mut tables = HashSet::new();
    let mut indexes = HashSet::new();
    for table in &schema.tables {
        consume(&mut remaining, 1)?;
        unique(&mut tables, &table.name)?;
        if table.columns.is_empty() || table.primary_key.is_empty() {
            return Err(invalid("a table needs columns and a primary key"));
        }
        consume(&mut remaining, table.columns.len())?;
        consume(&mut remaining, table.primary_key.len())?;
        consume(&mut remaining, table.indexes.len())?;
        let mut columns = HashSet::new();
        for column in &table.columns {
            unique(&mut columns, &column.name)?;
        }
        let mut primary = HashSet::new();
        for key in &table.primary_key {
            unique(&mut primary, key)?;
            let valid = table
                .columns
                .iter()
                .any(|column| column.name.eq_ignore_ascii_case(key) && !column.nullable);
            if !valid {
                return Err(invalid("primary-key column is unknown or nullable"));
            }
        }
        for index in &table.indexes {
            unique(&mut indexes, &index.name)?;
            if index.columns.is_empty() {
                return Err(invalid("an index needs columns"));
            }
            consume(&mut remaining, index.columns.len())?;
            let mut seen = HashSet::new();
            for column in &index.columns {
                unique(&mut seen, column)?;
                if !columns.contains(&column.to_ascii_lowercase()) {
                    return Err(invalid("index references an unknown column"));
                }
            }
        }
    }
    run(db, |db| {
        for table in &schema.tables {
            ensure_table(db, table)?;
            for index in &table.indexes {
                ensure_index(db, &table.name, index)?;
            }
        }
        Ok(())
    })
}

/// 返回主键索引中键列声明的排序规则；各列不一致时返回其中第一个非默认值。
fn primary_key_collation(db: &Connection, index: &str) -> Result<String, StorageError> {
    let mut statement = db
        .prepare("SELECT coll FROM pragma_index_xinfo(?1) WHERE key AND cid >= 0")
        .map_err(|error| db_error(StorageStage::Read, error))?;
    let mut rows = statement
        .query([index])
        .map_err(|error| db_error(StorageStage::Read, error))?;
    let mut collation = "BINARY".to_owned();
    while let Some(row) = rows
        .next()
        .map_err(|error| db_error(StorageStage::Read, error))?
    {
        let coll: String = row
            .get(0)
            .map_err(|error| db_error(StorageStage::Read, error))?;
        if coll != "BINARY" {
            return Ok(coll);
        }
        collation = coll;
    }
    Ok(collation)
}

fn consume(remaining: &mut usize, size: usize) -> Result<(), StorageError> {
    *remaining = remaining
        .checked_sub(size)
        .ok_or(StorageError::ResourceLimit("SQLite schema items"))?;
    Ok(())
}

fn unique(names: &mut HashSet<String>, name: &str) -> Result<(), StorageError> {
    ident(name)?;
    if name
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("sqlite_"))
    {
        return Err(invalid("SQLite internal names are reserved"));
    }
    names
        .try_reserve(1)
        .map_err(|_| StorageError::ResourceLimit("SQLite identifiers"))?;
    if !names.insert(name.to_ascii_lowercase()) {
        return Err(invalid("duplicate SQLite identifier"));
    }
    Ok(())
}

fn column_names(names: &[String]) -> Result<String, StorageError> {
    Ok(names
        .iter()
        .map(|name| ident(name))
        .collect::<Result<Vec<_>, _>>()?
        .join(","))
}

fn ensure_table(db: &Connection, schema: &DbTableSchema) -> Result<(), StorageError> {
    match query::table(db, &schema.name) {
        Ok(current) => {
            let columns_match = current.columns.len() == schema.columns.len()
                && current
                    .columns
                    .iter()
                    .zip(&schema.columns)
                    .all(|(left, right)| {
                        left.name.eq_ignore_ascii_case(&right.name)
                            && left.value_type == right.value_type
                            && left.nullable == right.nullable
                    });
            let key_matches = current.key.len() == schema.primary_key.len()
                && current
                    .key
                    .iter()
                    .zip(&schema.primary_key)
                    .all(|(left, right)| left.eq_ignore_ascii_case(right));
            if !columns_match || !key_matches {
                return Err(StorageError::Conflict(
                    "SQLite table schema is incompatible".into(),
                ));
            }
            let triggers: u64 = db.query_row(
                "SELECT count(*) FROM sqlite_schema WHERE type='trigger' AND tbl_name = ?1 COLLATE NOCASE",
                [&schema.name], |row| row.get(0),
            ).map_err(|error| db_error(StorageStage::Read, error))?;
            let foreign: u64 = db
                .query_row(
                    "SELECT count(*) FROM pragma_foreign_key_list(?1)",
                    [&schema.name],
                    |row| row.get(0),
                )
                .map_err(|error| db_error(StorageStage::Read, error))?;
            // 建表路径使用默认的 BINARY 排序规则。已有表的主键若声明了其他
            // 排序规则，同一个键的大小写或尾随空格匹配结果会与新建表不同，
            // Upsert 可能修改到另一条记录，因此按主键索引逐列核验。
            let mut primary = db
                .prepare("SELECT name FROM pragma_index_list(?1) WHERE origin = 'pk'")
                .map_err(|error| db_error(StorageStage::Read, error))?;
            let mut names = primary
                .query([&schema.name])
                .map_err(|error| db_error(StorageStage::Read, error))?;
            let mut primary_index = None;
            while let Some(row) = names
                .next()
                .map_err(|error| db_error(StorageStage::Read, error))?
            {
                primary_index = Some(
                    row.get::<_, String>(0)
                        .map_err(|error| db_error(StorageStage::Read, error))?,
                );
            }
            if let Some(index) = primary_index
                && primary_key_collation(db, &index)? != "BINARY"
            {
                return Err(StorageError::Conflict(
                    "SQLite primary-key collation is incompatible".into(),
                ));
            }
            let mut indexes = db
                .prepare(
                    "SELECT name FROM pragma_index_list(?1) WHERE \"unique\" AND origin != 'pk'",
                )
                .map_err(|error| db_error(StorageStage::Read, error))?;
            let mut names = indexes
                .query([&schema.name])
                .map_err(|error| db_error(StorageStage::Read, error))?;
            while let Some(row) = names
                .next()
                .map_err(|error| db_error(StorageStage::Read, error))?
            {
                let name: String = row
                    .get(0)
                    .map_err(|error| db_error(StorageStage::Read, error))?;
                if !schema
                    .indexes
                    .iter()
                    .any(|index| index.unique && index.name.eq_ignore_ascii_case(&name))
                {
                    return Err(StorageError::Conflict(
                        "undeclared unique SQLite constraint".into(),
                    ));
                }
            }
            if triggers != 0 || foreign != 0 {
                return Err(StorageError::Conflict(
                    "SQLite triggers and foreign keys are outside the declaration".into(),
                ));
            }
            return Ok(());
        }
        Err(StorageError::TableNotFound(_)) => {}
        Err(error) => return Err(error),
    }
    let mut definitions = Vec::new();
    for column in &schema.columns {
        let required = if column.nullable { "" } else { " NOT NULL" };
        definitions.push(format!(
            "{} {}{required}",
            ident(&column.name)?,
            sql_type(column.value_type)
        ));
    }
    definitions.push(format!(
        "PRIMARY KEY ({})",
        column_names(&schema.primary_key)?
    ));
    let sql = format!(
        "CREATE TABLE {} ({}) WITHOUT ROWID",
        ident(&schema.name)?,
        definitions.join(",")
    );
    db.execute(&sql, [])
        .map_err(|error| db_error(StorageStage::Write, error))?;
    Ok(())
}

fn ensure_index(db: &Connection, table: &str, index: &DbIndex) -> Result<(), StorageError> {
    let actual = db
        .query_row(
            "SELECT tbl_name FROM sqlite_schema WHERE type='index' AND name=?1 COLLATE NOCASE",
            [&index.name],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(|error| db_error(StorageStage::Read, error))?;
    if let Some(actual) = actual {
        if !actual.eq_ignore_ascii_case(table) {
            return Err(StorageError::Conflict(
                "SQLite index belongs to another table".into(),
            ));
        }
        let (unique, partial): (bool, bool) = db
            .query_row(
                "SELECT \"unique\",partial FROM pragma_index_list(?1) WHERE name=?2 COLLATE NOCASE",
                params![table, index.name],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(|error| db_error(StorageStage::Read, error))?;
        let mut statement = db
            .prepare(
                "SELECT name, \"desc\", coll FROM pragma_index_xinfo(?1) WHERE key ORDER BY seqno",
            )
            .map_err(|error| db_error(StorageStage::Read, error))?;
        let actual = statement
            .query_map([&index.name], |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, bool>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(|error| db_error(StorageStage::Read, error))?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|error| db_error(StorageStage::Read, error))?;
        if unique == index.unique
            && !partial
            && actual.len() == index.columns.len()
            && actual
                .iter()
                .zip(&index.columns)
                .all(|((field, desc, coll), name)| {
                    !desc
                        && coll.eq_ignore_ascii_case("binary")
                        && field
                            .as_ref()
                            .is_some_and(|field| field.eq_ignore_ascii_case(name))
                })
        {
            return Ok(());
        }
        return Err(StorageError::Conflict(
            "SQLite index declaration is incompatible".into(),
        ));
    }
    let unique = if index.unique { "UNIQUE " } else { "" };
    let sql = format!(
        "CREATE {unique}INDEX {} ON {} ({})",
        ident(&index.name)?,
        ident(table)?,
        column_names(&index.columns)?
    );
    db.execute(&sql, [])
        .map_err(|error| db_error(StorageStage::Write, error))?;
    Ok(())
}

fn update_error(error: StorageError) -> StorageError {
    match error {
        StorageError::InvalidQuery(message) => StorageError::InvalidUpdate(message),
        error => error,
    }
}

pub(super) fn update_atomic(
    db: &Connection,
    name: &str,
    key: &DbFilter,
    callback: RecordUpdater,
    bytes_limit: usize,
) -> Result<DbRecord, StorageError> {
    run(db, |db| {
        query::table(db, name)?
            .exact_key(key)
            .map_err(update_error)?;
        let current = query::query(db, name, key, 1, bytes_limit)
            .map_err(update_error)?
            .pop()
            .ok_or(StorageError::RecordNotFound)?;
        let changes = catch_unwind(AssertUnwindSafe(|| callback(current)))
            .map_err(|_| StorageError::InvalidUpdate("update callback panicked".into()))??;
        if !changes.is_empty() {
            query::update(db, name, key, &changes).map_err(update_error)?;
        }
        query::query(db, name, key, 1, bytes_limit)
            .map_err(update_error)?
            .pop()
            .ok_or(StorageError::RecordNotFound)
    })
}

pub(super) fn execute_transaction(
    db: &Connection,
    operations: &[DbWriteOperation],
) -> Result<Vec<u64>, StorageError> {
    let mut affected = Vec::new();
    affected
        .try_reserve_exact(operations.len())
        .map_err(|_| StorageError::ResourceLimit("SQLite transaction result"))?;
    run(db, |db| {
        for (index, operation) in operations.iter().enumerate() {
            let result = match operation {
                DbWriteOperation::Insert { table, record } => query::insert(db, table, record),
                DbWriteOperation::Upsert { table, record } => query::upsert(db, table, record),
                DbWriteOperation::Update {
                    table,
                    filter,
                    changes,
                } => query::update(db, table, filter, changes),
                DbWriteOperation::Delete { table, filter } => query::delete(db, table, filter),
            };
            affected.push(result.map_err(|source| StorageError::TransactionOperation {
                index,
                source: Box::new(source),
            })?);
        }
        Ok(())
    })?;
    Ok(affected)
}
