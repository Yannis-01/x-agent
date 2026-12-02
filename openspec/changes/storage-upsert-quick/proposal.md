# 主键原子新增或更新

调用方需要按自己声明的主键保存记录：存在则修改，不存在才新增。现有独立的 insert/update 无法直接表达这一原子操作。用户已授权实施。

新增通用 db_upsert 和组合事务中的 Upsert，不包含会话模型、任意 SQL、业务事件或结构迁移。继续在 codex/storage-foundation 工作树实施，沿用已确认的 Windows 本轮验收范围。
