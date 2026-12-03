use rusqlite::{
    Connection, OptionalExtension, params_from_iter,
    types::{Value, ValueRef},
};
use storage_contracts::storage::*;

use super::{db_error, invalid};

pub(super) fn ident(name: &str) -> Result<String, StorageError> {
    if name.is_empty() || name.as_bytes().contains(&0) || name.len() > 255 {
        return Err(invalid("invalid SQLite identifier"));
    }
    Ok(format!("\"{}\"", name.replace('"', "\"\"")))
}

pub(super) fn sql_type(kind: DbColumnType) -> &'static str {
    match kind {
        DbColumnType::Integer => "INTEGER",
        DbColumnType::Real => "REAL",
        DbColumnType::Text => "TEXT",
        DbColumnType::Blob => "BLOB",
    }
}

pub(super) struct Table {
    pub columns: Vec<DbColumn>,
    pub key: Vec<String>,
}

pub(super) fn table(db: &Connection, name: &str) -> Result<Table, StorageError> {
    ident(name)?;
    let is_table = db
        .query_row(
            "SELECT type FROM sqlite_schema WHERE name = ?1 COLLATE NOCASE",
            [name],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(|e| db_error(StorageStage::Read, e))?;
    match is_table.as_deref() {
        Some("table") => {}
        Some(_) => return Err(StorageError::Conflict("SQLite name is not a table".into())),
        None => return Err(StorageError::TableNotFound(name.into())),
    }
    let mut statement = db.prepare("SELECT name,type,\"notnull\",pk,hidden,dflt_value FROM pragma_table_xinfo(?1) ORDER BY cid")
        .map_err(|e| db_error(StorageStage::Read, e))?;
    let mut rows = statement
        .query([name])
        .map_err(|e| db_error(StorageStage::Read, e))?;
    let mut columns = Vec::new();
    let mut key = Vec::new();
    while let Some(row) = rows.next().map_err(|e| db_error(StorageStage::Read, e))? {
        let fields = || -> rusqlite::Result<_> {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, bool>(2)?,
                row.get::<_, u64>(3)?,
                row.get::<_, u8>(4)?,
                row.get::<_, Option<String>>(5)?,
            ))
        };
        let (name, kind, required, position, hidden, default) =
            fields().map_err(|e| db_error(StorageStage::Read, e))?;
        let kind = match kind.to_ascii_uppercase().as_str() {
            "INTEGER" => DbColumnType::Integer,
            "REAL" => DbColumnType::Real,
            "TEXT" => DbColumnType::Text,
            "BLOB" => DbColumnType::Blob,
            _ => return Err(StorageError::Conflict("unsupported column type".into())),
        };
        if hidden != 0 || default.is_some() {
            return Err(StorageError::Conflict(
                "hidden, generated and default columns require a different schema".into(),
            ));
        }
        if position != 0 {
            key.push((position, name.clone()));
        }
        columns.push(DbColumn {
            name,
            value_type: kind,
            nullable: !required,
        });
    }
    key.sort_unstable_by_key(|column| column.0);
    if key.is_empty() {
        return Err(StorageError::Conflict(
            "structured tables need an explicit primary key".into(),
        ));
    }
    Ok(Table {
        columns,
        key: key.into_iter().map(|entry| entry.1).collect(),
    })
}

impl Table {
    fn column(&self, name: &str) -> Result<&DbColumn, StorageError> {
        self.columns
            .iter()
            .find(|column| column.name.eq_ignore_ascii_case(name))
            .ok_or_else(|| invalid("unknown column"))
    }

    pub fn exact_key(&self, filter: &DbFilter) -> Result<(), StorageError> {
        no_page(filter)?;
        if filter.eq.len() != self.key.len()
            || self.key.iter().any(|name| {
                !filter.eq.iter().any(|(column, value)| {
                    column.eq_ignore_ascii_case(name) && *value != DbValue::Null
                })
            })
        {
            return Err(invalid(
                "atomic update requires the complete non-null primary key",
            ));
        }
        Ok(())
    }
}

fn value(column: &DbColumn, raw: &DbValue, match_null: bool) -> Result<Value, StorageError> {
    match (column.value_type, raw) {
        (_, DbValue::Null) if column.nullable || match_null => Ok(Value::Null),
        (DbColumnType::Integer, DbValue::Integer(value)) => Ok(Value::Integer(*value)),
        (DbColumnType::Real, DbValue::Real(value)) if value.is_finite() => Ok(Value::Real(*value)),
        (DbColumnType::Text, DbValue::Text(value)) => Ok(Value::Text(value.clone())),
        (DbColumnType::Blob, DbValue::Blob(value)) => Ok(Value::Blob(value.clone())),
        _ => Err(invalid("value does not fit its declared column")),
    }
}

pub(super) fn no_page(filter: &DbFilter) -> Result<(), StorageError> {
    if filter.order_by.is_some() || filter.offset.is_some() || filter.limit.is_some() {
        return Err(invalid(
            "ordering and pagination are only available for queries",
        ));
    }
    Ok(())
}

fn predicate(
    table: &Table,
    filter: &DbFilter,
    params: &mut Vec<Value>,
) -> Result<String, StorageError> {
    let mut terms = Vec::new();
    for (index, (name, raw)) in filter.eq.iter().enumerate() {
        if filter
            .eq
            .iter()
            .take(index)
            .any(|(other, _)| other.eq_ignore_ascii_case(name))
        {
            return Err(invalid("duplicate filter column"));
        }
        let column = table.column(name)?;
        let name = ident(name)?;
        if *raw == DbValue::Null {
            terms.push(format!("{name} IS NULL"));
        } else {
            params.push(value(column, raw, true)?);
            terms.push(format!("{name} = ?"));
        }
    }
    if terms.is_empty() {
        return Ok(String::new());
    }
    Ok(format!(" WHERE {}", terms.join(" AND ")))
}

pub(super) fn query(
    db: &Connection,
    name: &str,
    filter: &DbFilter,
    rows_limit: usize,
    bytes_limit: usize,
) -> Result<Vec<DbRecord>, StorageError> {
    let table = table(db, name)?;
    let mut params = Vec::new();
    let predicate = predicate(&table, filter, &mut params)?;
    let limit = filter.limit.unwrap_or(rows_limit);
    if limit > rows_limit {
        return Err(StorageError::ResourceLimit("SQLite query row limit"));
    }
    let mut order = Vec::new();
    if let Some((field, direction)) = &filter.order_by {
        table.column(field)?;
        let direction = match direction {
            OrderDirection::Asc => "ASC",
            OrderDirection::Desc => "DESC",
        };
        order.push(format!("{} {direction}", ident(field)?));
    }
    for name in &table.key {
        if filter
            .order_by
            .as_ref()
            .is_none_or(|(field, _)| !field.eq_ignore_ascii_case(name))
        {
            order.push(format!("{} ASC", ident(name)?));
        }
    }
    let names = table
        .columns
        .iter()
        .map(|column| ident(&column.name))
        .collect::<Result<Vec<_>, _>>()?;
    let sql = format!(
        "SELECT {} FROM {}{predicate} ORDER BY {} LIMIT ? OFFSET ?",
        names.join(","),
        ident(name)?,
        order.join(",")
    );
    let limit =
        i64::try_from(limit).map_err(|_| StorageError::ResourceLimit("SQLite query row limit"))?;
    let offset =
        i64::try_from(filter.offset.unwrap_or(0)).map_err(|_| invalid("SQLite offset overflow"))?;
    params.extend([Value::Integer(limit), Value::Integer(offset)]);
    let mut statement = db
        .prepare(&sql)
        .map_err(|e| db_error(StorageStage::Read, e))?;
    let mut rows = statement
        .query(params_from_iter(params))
        .map_err(|e| db_error(StorageStage::Read, e))?;
    let mut output = Vec::new();
    let mut bytes = 0_usize;
    while let Some(row) = rows.next().map_err(|e| db_error(StorageStage::Read, e))? {
        let mut record = DbRecord::new();
        for (index, column) in table.columns.iter().enumerate() {
            let raw = row
                .get_ref(index)
                .map_err(|e| db_error(StorageStage::Read, e))?;
            let length = match raw {
                ValueRef::Null => 0,
                ValueRef::Integer(_) | ValueRef::Real(_) => 8,
                ValueRef::Text(value) | ValueRef::Blob(value) => value.len(),
            };
            bytes = bytes
                .checked_add(length)
                .and_then(|sum| sum.checked_add(column.name.len()))
                .filter(|sum| *sum <= bytes_limit)
                .ok_or(StorageError::ResourceLimit("SQLite query result bytes"))?;
            let value = decode(raw, column)?;
            record.insert(column.name.clone(), value);
        }
        output
            .try_reserve(1)
            .map_err(|_| StorageError::ResourceLimit("SQLite result allocation"))?;
        output.push(record);
    }
    Ok(output)
}

fn decode(raw: ValueRef<'_>, column: &DbColumn) -> Result<DbValue, StorageError> {
    match (column.value_type, raw) {
        (_, ValueRef::Null) if column.nullable => Ok(DbValue::Null),
        (DbColumnType::Integer, ValueRef::Integer(value)) => Ok(DbValue::Integer(value)),
        (DbColumnType::Real, ValueRef::Real(value)) if value.is_finite() => {
            Ok(DbValue::Real(value))
        }
        (DbColumnType::Text, ValueRef::Text(value)) => {
            let value = std::str::from_utf8(value)
                .map_err(|_| StorageError::Conflict("invalid stored text encoding".into()))?;
            Ok(DbValue::Text(value.to_owned()))
        }
        (DbColumnType::Blob, ValueRef::Blob(value)) => Ok(DbValue::Blob(value.to_vec())),
        _ => Err(StorageError::Conflict(
            "stored value conflicts with declared SQLite type".into(),
        )),
    }
}

pub(super) fn count(db: &Connection, name: &str, filter: &DbFilter) -> Result<u64, StorageError> {
    no_page(filter)?;
    let table = table(db, name)?;
    let mut params = Vec::new();
    let predicate = predicate(&table, filter, &mut params)?;
    let sql = format!("SELECT count(*) FROM {}{predicate}", ident(name)?);
    db.query_row(&sql, params_from_iter(params), |row| row.get(0))
        .map_err(|e| db_error(StorageStage::Read, e))
}

pub(super) fn insert(db: &Connection, name: &str, record: &DbRecord) -> Result<u64, StorageError> {
    write_record(db, name, record, false)
}

pub(super) fn upsert(db: &Connection, name: &str, record: &DbRecord) -> Result<u64, StorageError> {
    write_record(db, name, record, true)
}

fn write_record(
    db: &Connection,
    name: &str,
    record: &DbRecord,
    upsert: bool,
) -> Result<u64, StorageError> {
    let table = table(db, name)?;
    if upsert
        && table
            .key
            .iter()
            .any(|key| record.get(key).is_none_or(|value| *value == DbValue::Null))
    {
        return Err(invalid("upsert requires the complete non-null primary key"));
    }
    let mut fields = Vec::new();
    let mut params = Vec::new();
    fields
        .try_reserve_exact(table.columns.len())
        .map_err(|_| StorageError::ResourceLimit("SQLite insert fields"))?;
    params
        .try_reserve_exact(table.columns.len())
        .map_err(|_| StorageError::ResourceLimit("SQLite insert values"))?;
    for key in record.keys() {
        table.column(key)?;
    }
    for column in &table.columns {
        fields.push(ident(&column.name)?);
        if let Some(raw) = record.get(&column.name) {
            params.push(value(column, raw, false)?);
        } else if column.nullable {
            params.push(Value::Null);
        } else {
            return Err(invalid("missing required column"));
        }
    }
    // 字段名必须没有歧义，并使用结构查询返回的实际列名。
    if record
        .keys()
        .any(|key| !table.columns.iter().any(|column| &column.name == key))
    {
        return Err(invalid("record uses a non-canonical column name"));
    }
    let mut parameters = String::new();
    let capacity = fields
        .len()
        .checked_mul(2)
        .ok_or(StorageError::ResourceLimit("SQLite parameter list"))?;
    parameters
        .try_reserve_exact(capacity)
        .map_err(|_| StorageError::ResourceLimit("SQLite parameter list"))?;
    for index in 0..fields.len() {
        if index != 0 {
            parameters.push(',');
        }
        parameters.push('?');
    }
    let mut sql = format!(
        "INSERT INTO {} ({}) VALUES ({parameters})",
        ident(name)?,
        fields.join(",")
    );
    if upsert {
        let mut keys = Vec::new();
        keys.try_reserve_exact(table.key.len())
            .map_err(|_| StorageError::ResourceLimit("SQLite upsert key"))?;
        for key in &table.key {
            keys.push(ident(key)?);
        }
        let mut edits = Vec::new();
        edits
            .try_reserve_exact(record.len())
            .map_err(|_| StorageError::ResourceLimit("SQLite upsert fields"))?;
        for field in record.keys() {
            if !table.key.iter().any(|key| key == field) {
                let quoted = ident(field)?;
                edits.push(format!("{quoted}=excluded.{quoted}"));
            }
        }
        // 冲突目标仅为声明的主键；其他唯一约束冲突继续报错。
        // 只更新调用方显式给出的字段，避免缺省 NULL 清空已有可空字段。
        sql.push_str(&format!(" ON CONFLICT ({}) DO ", keys.join(",")));
        if edits.is_empty() {
            sql.push_str("NOTHING");
        } else {
            sql.push_str("UPDATE SET ");
            sql.push_str(&edits.join(","));
        }
    }
    execute(db, &sql, params)
}

pub(super) fn update(
    db: &Connection,
    name: &str,
    filter: &DbFilter,
    changes: &DbRecord,
) -> Result<u64, StorageError> {
    no_page(filter)?;
    let table = table(db, name)?;
    if changes.is_empty() {
        return Err(invalid("update has no changes"));
    }
    let mut params = Vec::new();
    let mut edits = Vec::new();
    for (key, raw) in changes {
        let column = table.column(key)?;
        if table.key.iter().any(|name| name.eq_ignore_ascii_case(key)) {
            return Err(invalid("update cannot modify the primary key"));
        }
        if key != &column.name {
            return Err(invalid("record uses a non-canonical column name"));
        }
        edits.push(format!("{} = ?", ident(key)?));
        params.push(value(column, raw, false)?);
    }
    let predicate = predicate(&table, filter, &mut params)?;
    let sql = format!("UPDATE {} SET {}{predicate}", ident(name)?, edits.join(","));
    execute(db, &sql, params)
}

pub(super) fn delete(db: &Connection, name: &str, filter: &DbFilter) -> Result<u64, StorageError> {
    no_page(filter)?;
    let table = table(db, name)?;
    let mut params = Vec::new();
    let predicate = predicate(&table, filter, &mut params)?;
    let sql = format!("DELETE FROM {}{predicate}", ident(name)?);
    execute(db, &sql, params)
}

fn execute(db: &Connection, statement: &str, params: Vec<Value>) -> Result<u64, StorageError> {
    let count = db
        .execute(statement, params_from_iter(params))
        .map_err(|e| db_error(StorageStage::Write, e))?;
    u64::try_from(count).map_err(|_| StorageError::ResourceLimit("SQLite affected rows"))
}
