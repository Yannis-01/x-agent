#[path = "plugin/permission_evaluate.rs"]
mod permission_evaluate;
// 这个套件用不到其他测试文件共享的全部辅助函数，未用到的部分不算错误。
#[allow(dead_code)]
mod support;
