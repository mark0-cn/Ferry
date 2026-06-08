//! Command specs (Fig-style): per-tool subcommands and flags with short
//! descriptions, driving richer completions. Hand-authored compact registry
//! (inspired by the MIT-licensed `@withfig/autocomplete` spec shape) so it stays
//! offline and dependency-free. `describe()` powers the dim hint column in the
//! completion popup.

pub(super) struct Spec {
    /// Top-level command description.
    pub desc: &'static str,
    /// (subcommand, description).
    pub subs: &'static [(&'static str, &'static str)],
    /// (flag, description) — common flags worth instant, described completion.
    pub flags: &'static [(&'static str, &'static str)],
}

macro_rules! spec {
    ($desc:expr, subs: [$(($s:expr,$sd:expr)),* $(,)?], flags: [$(($f:expr,$fd:expr)),* $(,)?]) => {
        Spec { desc: $desc, subs: &[$(($s,$sd)),*], flags: &[$(($f,$fd)),*] }
    };
}

/// Look up the spec for a command (by its program name).
fn lookup(cmd: &str) -> Option<&'static Spec> {
    Some(match cmd {
        "git" => &GIT,
        "docker" => &DOCKER,
        "docker-compose" => &DOCKER_COMPOSE,
        "kubectl" => &KUBECTL,
        "cargo" => &CARGO,
        "npm" => &NPM,
        "systemctl" => &SYSTEMCTL,
        "apt" | "apt-get" => &APT,
        "go" => &GO,
        _ => return None,
    })
}

/// Subcommands for `cmd` (empty if unknown).
pub(super) fn subcommands(cmd: &str) -> &'static [(&'static str, &'static str)] {
    lookup(cmd).map(|s| s.subs).unwrap_or(&[])
}

/// Common flags for `cmd` (empty if unknown).
pub(super) fn flags(cmd: &str) -> &'static [(&'static str, &'static str)] {
    lookup(cmd).map(|s| s.flags).unwrap_or(&[])
}

/// Description for a top-level command, if known.
pub(super) fn command_desc(cmd: &str) -> Option<&'static str> {
    lookup(cmd).map(|s| s.desc).or_else(|| {
        COMMON_DESCS
            .iter()
            .find(|(c, _)| *c == cmd)
            .map(|(_, d)| *d)
    })
}

/// Description for a completion candidate (e.g. `"git checkout"` → its help text,
/// `"git --version"` → flag help, `"docker"` → command help). `None` = no hint.
pub(super) fn describe(candidate: &str) -> Option<&'static str> {
    let t = candidate.trim();
    let head = t.split_whitespace().next()?;
    let last = t.rsplit(' ').next().unwrap_or(t);
    if last == head {
        return command_desc(head);
    }
    if last.starts_with('-') {
        flags(head)
            .iter()
            .find(|(f, _)| *f == last)
            .map(|(_, d)| *d)
    } else {
        subcommands(head)
            .iter()
            .find(|(s, _)| *s == last)
            .map(|(_, d)| *d)
    }
}

/// Short descriptions for common one-word commands (first-word completion hints).
const COMMON_DESCS: &[(&str, &str)] = &[
    ("ls", "列出目录内容"),
    ("cd", "切换目录"),
    ("cat", "拼接并打印文件"),
    ("grep", "按模式搜索文本"),
    ("find", "查找文件"),
    ("rm", "删除文件/目录"),
    ("cp", "复制文件/目录"),
    ("mv", "移动/重命名"),
    ("mkdir", "新建目录"),
    ("chmod", "修改权限"),
    ("chown", "修改属主"),
    ("ps", "进程状态"),
    ("kill", "结束进程"),
    ("top", "实时进程监控"),
    ("htop", "交互式进程监控"),
    ("df", "磁盘空间使用"),
    ("du", "目录占用大小"),
    ("free", "内存使用"),
    ("tar", "归档/解包"),
    ("curl", "传输 URL 数据"),
    ("wget", "下载文件"),
    ("ssh", "远程登录"),
    ("scp", "安全复制文件"),
    ("rsync", "增量同步文件"),
    ("systemctl", "管理 systemd 服务"),
    ("journalctl", "查看 systemd 日志"),
    ("docker", "容器管理"),
    ("kubectl", "Kubernetes 命令行"),
    ("git", "版本控制"),
    ("make", "构建工具"),
    ("cargo", "Rust 包管理/构建"),
    ("npm", "Node 包管理"),
    ("python", "Python 解释器"),
    ("python3", "Python 3 解释器"),
    ("pip", "Python 包管理"),
    ("tail", "查看文件末尾"),
    ("head", "查看文件开头"),
    ("less", "分页查看"),
    ("watch", "周期执行命令"),
    ("netstat", "网络连接状态"),
    ("ss", "套接字统计"),
    ("ping", "测试网络连通"),
];

static GIT: Spec = spec!(
    "版本控制",
    subs: [
        ("status", "查看工作区状态"),
        ("add", "添加改动到暂存区"),
        ("commit", "提交暂存的改动"),
        ("push", "推送到远程"),
        ("pull", "拉取并合并远程"),
        ("clone", "克隆仓库"),
        ("checkout", "切换分支/恢复文件"),
        ("switch", "切换分支"),
        ("restore", "恢复工作区文件"),
        ("branch", "管理分支"),
        ("merge", "合并分支"),
        ("rebase", "变基"),
        ("log", "查看提交历史"),
        ("diff", "查看差异"),
        ("stash", "暂存改动"),
        ("fetch", "获取远程更新"),
        ("reset", "重置 HEAD/暂存区"),
        ("remote", "管理远程仓库"),
        ("tag", "管理标签"),
        ("init", "新建仓库"),
        ("cherry-pick", "挑拣提交"),
    ],
    flags: [
        ("--help", "显示帮助"),
        ("--version", "显示版本"),
        ("--all", "作用于全部"),
        ("--force", "强制执行"),
    ]
);

static DOCKER: Spec = spec!(
    "容器管理",
    subs: [
        ("ps", "列出容器"),
        ("images", "列出镜像"),
        ("run", "运行新容器"),
        ("exec", "在容器中执行命令"),
        ("build", "构建镜像"),
        ("pull", "拉取镜像"),
        ("push", "推送镜像"),
        ("logs", "查看容器日志"),
        ("stop", "停止容器"),
        ("start", "启动容器"),
        ("restart", "重启容器"),
        ("rm", "删除容器"),
        ("rmi", "删除镜像"),
        ("compose", "Compose 多容器编排"),
        ("inspect", "查看详细信息"),
        ("network", "管理网络"),
        ("volume", "管理数据卷"),
        ("stats", "资源使用统计"),
    ],
    flags: [
        ("--help", "显示帮助"),
        ("-d", "后台运行"),
        ("-it", "交互式 + 终端"),
        ("--rm", "退出后删除容器"),
    ]
);

static DOCKER_COMPOSE: Spec = spec!(
    "Compose 多容器编排",
    subs: [
        ("up", "创建并启动服务"),
        ("down", "停止并移除"),
        ("ps", "列出服务"),
        ("logs", "查看服务日志"),
        ("build", "构建服务镜像"),
        ("restart", "重启服务"),
        ("exec", "在服务中执行"),
        ("pull", "拉取服务镜像"),
    ],
    flags: [("-d", "后台运行"), ("--build", "启动前重建镜像")]
);

static KUBECTL: Spec = spec!(
    "Kubernetes 命令行",
    subs: [
        ("get", "列出资源"),
        ("describe", "查看资源详情"),
        ("apply", "应用配置"),
        ("delete", "删除资源"),
        ("logs", "查看 Pod 日志"),
        ("exec", "在 Pod 中执行"),
        ("port-forward", "端口转发"),
        ("scale", "伸缩副本数"),
        ("rollout", "管理发布"),
        ("config", "管理 kubeconfig"),
        ("edit", "在线编辑资源"),
    ],
    flags: [
        ("-n", "指定命名空间"),
        ("-A", "所有命名空间"),
        ("-o", "输出格式"),
        ("-f", "从文件读取"),
    ]
);

static CARGO: Spec = spec!(
    "Rust 包管理/构建",
    subs: [
        ("build", "编译当前包"),
        ("run", "编译并运行"),
        ("test", "运行测试"),
        ("check", "检查不产出二进制"),
        ("clippy", "Lint 检查"),
        ("fmt", "格式化代码"),
        ("add", "添加依赖"),
        ("remove", "移除依赖"),
        ("new", "新建包"),
        ("init", "初始化包"),
        ("update", "更新依赖"),
        ("clean", "清理产物"),
        ("doc", "生成文档"),
        ("bench", "运行基准测试"),
        ("publish", "发布到 crates.io"),
    ],
    flags: [
        ("--release", "发布优化构建"),
        ("--workspace", "作用于整个工作区"),
        ("-p", "指定包"),
        ("--all-features", "启用全部特性"),
    ]
);

static NPM: Spec = spec!(
    "Node 包管理",
    subs: [
        ("install", "安装依赖"),
        ("ci", "按 lockfile 安装"),
        ("run", "运行脚本"),
        ("start", "启动项目"),
        ("test", "运行测试"),
        ("build", "构建项目"),
        ("init", "初始化项目"),
        ("update", "更新依赖"),
        ("publish", "发布包"),
        ("uninstall", "卸载依赖"),
    ],
    flags: [
        ("-g", "全局安装"),
        ("--save-dev", "存为开发依赖"),
        ("--production", "仅生产依赖"),
    ]
);

static SYSTEMCTL: Spec = spec!(
    "管理 systemd 服务",
    subs: [
        ("status", "查看服务状态"),
        ("start", "启动服务"),
        ("stop", "停止服务"),
        ("restart", "重启服务"),
        ("reload", "重载配置"),
        ("enable", "开机自启"),
        ("disable", "取消自启"),
        ("list-units", "列出单元"),
        ("daemon-reload", "重载 systemd"),
        ("is-active", "是否在运行"),
    ],
    flags: [("--now", "同时启动/停止"), ("--user", "用户级单元")]
);

static APT: Spec = spec!(
    "Debian 包管理",
    subs: [
        ("install", "安装软件包"),
        ("remove", "卸载软件包"),
        ("purge", "卸载并删配置"),
        ("update", "更新索引"),
        ("upgrade", "升级软件包"),
        ("search", "搜索软件包"),
        ("show", "查看包信息"),
        ("list", "列出软件包"),
        ("autoremove", "清理无用依赖"),
    ],
    flags: [("-y", "自动确认"), ("--no-install-recommends", "不装推荐包")]
);

static GO: Spec = spec!(
    "Go 工具链",
    subs: [
        ("build", "编译包"),
        ("run", "编译并运行"),
        ("test", "运行测试"),
        ("get", "添加/更新依赖"),
        ("mod", "管理模块"),
        ("install", "安装命令"),
        ("fmt", "格式化代码"),
        ("vet", "静态检查"),
        ("clean", "清理产物"),
    ],
    flags: [("-v", "详细输出"), ("-race", "竞态检测")]
);
