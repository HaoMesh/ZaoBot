use thiserror::Error;

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("数据库错误: {0}")]
    Db(#[from] rusqlite::Error),

    #[error("文件操作失败: {0}")]
    Io(#[from] std::io::Error),

    #[error("密码哈希计算失败")]
    Hash,

    #[error("参数不合法: {0}")]
    Invalid(String),

    #[error("找不到 {0}")]
    NotFound(String),
}

pub type Result<T> = std::result::Result<T, CoreError>;
