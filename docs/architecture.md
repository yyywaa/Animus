# 从一条消息看懂 Animus

桌面端负责交互，本机 Rust 节点负责运行角色。Android 可以连接已有节点。读代码时，先区分两条路径：手机继续访问同一个在线节点，以及两台完整节点同步各自保存的事件。

## 模块目录

| 从哪里开始 | 负责什么 | 相关示例 |
| --- | --- | --- |
| [desktop](../desktop) · [client](../client/src) | React 界面、Electron 主进程和 TypeScript API 客户端 | [任务中心](task-center.md)、[记忆管理](memory-studio.md) |
| [android](../android) | Kotlin 界面及移动端 Iroh 接入 | [手机配对](../README.md#固定主机端口并配对连接) |
| [network](../node/src/network) | HTTP 路由、P2P 协议与入站授权 | [文件传输](peer-files.md) |
| [runtime](../node/src/runtime) | 编排一轮对话、模型请求、工具执行及后台任务 | [角色运行时](../node/src/runtime/engine.rs)、[模型接口](../node/src/runtime/llm.rs) |
| [core](../node/src/core) | 定义事件，用纯函数校验事件、归约状态 | [状态归约](../node/src/core/state.rs) |
| [storage](../node/src/storage) | SQLite 账本、同步、备份恢复 | [本地存储](../node/src/storage) |
| [cloud](../cloud) | 可选的 Worker、D1 账本和 R2 对象存储 | [云端配置](../README.md#4-云端同步与备份可选) |
| [plugins](../plugins) · [scripts](../scripts) | 扩展能力与构建、安装脚本 | [搜索插件](../plugins/search) |

## 架构图

箭头表示调用或访问方向。每台完整节点都可以运行图中节点框内的模块。

```mermaid
flowchart TB
  UI[桌面界面] --> SDK[TypeScript 客户端]
  SDK --> IPC[Electron 主进程]
  IPC -->|HTTP| Net
  Phone[Android] -->|Iroh| Net
  subgraph Node[完整节点]
    Net[Network] --> RT[Runtime]
    RT --> Core[Core 事件与状态]
    RT --> Store[Storage]
    Store --> DB[(本地 SQLite)]
  end
  Net <-->|Iroh| Peer[其他已配对节点]
  RT --> Model[模型接口]
  RT --> Tools[工具与插件]
  Store -->|可选同步与备份| Worker[Cloudflare Worker]
  Worker --> D1[(D1)]
  Worker --> R2[(R2)]
```

**依赖边界**：路由解析请求，运行时协调副作用，存储层提供读写接口。Core 不访问文件、网络、模型或数据库。比如要增加一种记忆更新规则，先在 Core 定义事件和重放规则，再接入运行时与存储，最后更新客户端。仅调整记忆面板布局时，改动留在桌面端。详见[项目架构约定](../AGENTS.md)。

## 时序图：桌面端发送一条消息

以无需调用工具的成功路径为例。入口是 [send_message_stream](../node/src/network/routes_characters.rs)，执行过程见 [handle_user_input_stream](../node/src/runtime/engine.rs)。

```mermaid
sequenceDiagram
  participant UI as 桌面端
  participant API as 本机 HTTP API
  participant RT as 角色运行时
  participant DB as SQLite
  participant C as Core
  participant M as 模型服务
  UI->>API: POST /api/v1/characters/{id}/messages/stream
  API->>RT: 按角色取得运行时，传入消息
  RT->>DB: 持久化输入事件
  RT->>C: 更新角色状态与本地上下文
  RT->>M: 请求生成回复
  loop 接收文本片段
    M-->>RT: 增量文本
    RT-->>API: 运行时事件
    API-->>UI: SSE 推送
  end
  RT->>DB: 持久化回复事件
  RT->>C: 归约已提交事件
```

## 流程图：选择跨设备方式

```mermaid
flowchart TD
  A{要在哪儿继续工作} -->|手机| B{原节点在线且可达吗}
  B -->|否| C[恢复原节点连接]
  B -->|是| D[配对并由原节点授予 client_chat]
  D --> E[查看对话并继续发送消息]
  A -->|另一台完整节点| F{需要共享长期记忆吗}
  F -->|否| G[独立使用本机角色]
  F -->|是| H[配置同一云端账本并同步]
  H --> I[使用共享记忆与经历构建本机上下文]
  A -->|只需访问远端文件| J[由目标设备授权远程工具]
  J --> K[检查工具权限与访问范围]
```

配对本身不会同步所有数据。远程工具可以接触目标设备上的文件，授权前请核对[权限表](../README.md#权限域说明)和[项目约定](../AGENTS.md)。
