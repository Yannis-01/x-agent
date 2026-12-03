# 内嵌 tokenizer 词表

## glm4.tokenizer.gz

- 来源：`THUDM/glm-4-9b-chat` 的 `tokenizer.model`（tiktoken 格式，`<base64 token> <rank>` 每行一条）
- 上游地址：<https://huggingface.co/THUDM/glm-4-9b-chat>
- 原始大小：2,623,634 字节，151,329 条 mergeable ranks
- 本目录文件：`gzip -9` 压缩包，1,168,833 字节（运行时首次计数时解压）
- 校验和：
  - 原始：`sha256 5a493598071550244b2ee7f26118f3edec2150b9dfa967929a99052ac83fe716`
  - 压缩：`sha256 6e99dc0e01813f70156fed90bfc53678d394b6121c410d80bf21734ddfde86e6`
- 预分词正则：与上游 `ChatGLM4Tokenizer.pat_str` 一致，见 `src/codeagent/context_token_meter/tokenizer.rs` 的 `GLM4_PATTERN`
- 许可：遵循上游模型许可（`THUDM/glm-4-9b-chat` 仓库 LICENSE），仅用于本地 token 计量，不参与模型推理

## 更新方式

```bash
curl -sL -o tokenizer.model https://huggingface.co/THUDM/glm-4-9b-chat/resolve/main/tokenizer.model
python -c "import gzip,pathlib; p=pathlib.Path('tokenizer.model'); out=pathlib.Path('glm4.tokenizer.gz'); out.write_bytes(gzip.compress(p.read_bytes(), compresslevel=9, mtime=0))"
```

更新后请同步 `tokenizer.rs` 的词表条目数断言（`vocabulary_len`）与本节校验和。
