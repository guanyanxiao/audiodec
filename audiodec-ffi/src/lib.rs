//! audiodec 的 C ABI 层。
//!
//! 只做参数校验与边界防护，禁止出现解码逻辑（docs/02 第二编）。
//! 每个 `extern "C"` 入口必须 `catch_unwind`，捕获后置 poisoned 并返回
//! `AUDIO_DECODER_INTERNAL`（docs/02 7.5、裁定 C-02）。

// 函数表按 docs/02 7.2 在 M1 落地；头文件 include/audio_decoder.h 手写，禁止 bindgen。
