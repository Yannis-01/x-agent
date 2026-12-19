//! session-media 的业务 trait 接口。

use crate::BoxFuture;
use crate::SessionId;
use crate::session::session_media::{
    MediaCacheControl, MediaError, MediaFilter, MediaMeta, MediaPath, MediaSpaceControl, MediaType,
    MediaUpdate,
};
use std::path::PathBuf;

/// 会话媒体的增删改查列、空间管控与内存缓存。
pub trait SessionMediaApi: Send + Sync {
    /// 读取一条媒体的元信息。
    ///
    /// 读取文件头并校验文件名/类型；文件不存在返回 `NotFound`。
    /// # 参数
    /// - `session_id`：接口的会话 ID；`path` 为 `session-media:///<type>/<id>` 时用它补齐，带 `sid` 的
    ///   路径忽略这个参数。
    /// - `path`：媒体 URI 字符串。
    /// # 返回值
    /// 元信息；会话目录或媒体文件不存在时返回 `NotFound`。
    fn get_media<'a>(
        &'a self,
        session_id: &'a SessionId,
        path: &'a str,
    ) -> BoxFuture<'a, Result<MediaMeta, MediaError>>;

    /// 返回媒体的绝对文件系统路径。
    ///
    /// 与 [`Self::get_media`] 一样校验真实文件、文件名与文件头；文件不存在返回 `NotFound`。
    /// `path` 的会话补齐规则与 [`Self::get_media`] 相同。
    fn get_media_absolute_path<'a>(
        &'a self,
        session_id: &'a SessionId,
        path: &'a str,
    ) -> BoxFuture<'a, Result<PathBuf, MediaError>>;

    /// 读取媒体的完整字节，并把本次读取放入内存缓存。
    fn load_media<'a>(
        &'a self,
        session_id: &'a SessionId,
        path: &'a str,
    ) -> BoxFuture<'a, Result<Vec<u8>, MediaError>>;

    /// 只从内存缓存读取媒体字节。
    ///
    /// 命中时刷新最近使用时间；未命中返回 `CacheMiss`，不读取磁盘。
    fn load_media_with_cache<'a>(
        &'a self,
        session_id: &'a SessionId,
        path: &'a str,
    ) -> BoxFuture<'a, Result<Vec<u8>, MediaError>>;

    /// 写入一条新媒体并返回完整路径。
    ///
    /// 会话目录必须已经存在（或存在同名转录），否则返回 `NotFound`。写入成功后执行
    /// 匹配的空间策略。
    fn to_media<'a>(
        &'a self,
        session_id: &'a SessionId,
        media_type: MediaType,
        subtype: Option<&'a str>,
        bytes: &'a [u8],
    ) -> BoxFuture<'a, Result<MediaPath, MediaError>>;

    /// 删除一条媒体及其索引项。
    ///
    /// 索引项存在而文件已丢失时仍返回成功；索引项与文件都不存在时返回 `NotFound`。
    fn delete_media<'a>(
        &'a self,
        session_id: &'a SessionId,
        path: &'a str,
    ) -> BoxFuture<'a, Result<(), MediaError>>;

    /// 列出媒体；`session_id` 为 `None` 时跨全部会话列出。
    ///
    /// 顺序为创建时间降序、路径升序；`filter.limit` 在排序之后截断。
    fn list_media<'a>(
        &'a self,
        session_id: Option<&'a SessionId>,
        filter: &'a MediaFilter,
    ) -> BoxFuture<'a, Result<Vec<MediaMeta>, MediaError>>;

    /// 更新一条媒体的字节或子类型；两者都缺省时不做修改。
    fn update_media<'a>(
        &'a self,
        session_id: &'a SessionId,
        path: &'a str,
        update: &'a MediaUpdate,
    ) -> BoxFuture<'a, Result<MediaMeta, MediaError>>;

    /// 按内容摘要查一份会话媒体是否还在。
    ///
    /// 摘要按 SHA-256 的 64 位小写十六进制传入。只读查询：不写索引、不做回收，也不改变空间
    /// 策略；索引里没有该摘要、摘要不是合法十六进制，或登记的文件已被移除时返回 `None`。
    /// 这是给「按摘要判断引用是否可用」的调用方用的独立查询，与写入路径的去重逻辑无关。
    fn lookup_media_by_digest<'a>(
        &'a self,
        session_id: &'a SessionId,
        digest: &'a str,
    ) -> BoxFuture<'a, Result<Option<MediaMeta>, MediaError>>;

    /// 注册或替换一个磁盘空间策略，并立即执行一次。
    fn register_media_space_control<'a>(
        &'a self,
        control: MediaSpaceControl,
    ) -> BoxFuture<'a, Result<(), MediaError>>;

    /// 注册或替换一个内存缓存策略，并立即按新上限裁剪。
    fn register_media_cache_control<'a>(
        &'a self,
        control: MediaCacheControl,
    ) -> BoxFuture<'a, Result<(), MediaError>>;
}
