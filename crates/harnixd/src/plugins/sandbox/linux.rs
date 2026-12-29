//! Linux 插件进程只挂载插件包和私有目录，用 seccomp 限制进程创建和网络。
use super::{PluginError, PluginSandboxPolicy, build_linux_bwrap_args};
use command_fds::{CommandFdExt, FdMapping};
use seccompiler::{
    BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompFilter,
    SeccompRule,
};
use std::{
    collections::BTreeMap,
    io::{Seek, Write},
    process::{Command, Stdio},
};

fn unavailable(err: impl std::fmt::Display) -> PluginError {
    PluginError::new(
        "SANDBOX_UNAVAILABLE",
        format!("无法启用 Linux 插件隔离：{err}"),
    )
}

fn filter(allow_subprocess: bool) -> Result<BpfProgram, PluginError> {
    let mut rules = BTreeMap::new();
    for nr in [
        libc::SYS_socket,
        libc::SYS_io_uring_setup,
        libc::SYS_unshare,
        libc::SYS_setns,
        libc::SYS_mount,
        libc::SYS_ptrace,
        libc::SYS_bpf,
    ] {
        rules.insert(nr, Vec::new());
    }
    if !allow_subprocess {
        for nr in [
            libc::SYS_clone3,
            #[cfg(target_arch = "x86_64")]
            libc::SYS_fork,
            #[cfg(target_arch = "x86_64")]
            libc::SYS_vfork,
        ] {
            rules.insert(nr, Vec::new());
        }
        // 组件自己的线程可以继续运行。clone3 的参数在指针后，返回 ENOSYS 让 libc 用 clone。
        let new_process = SeccompCondition::new(
            0,
            SeccompCmpArgLen::Dword,
            SeccompCmpOp::MaskedEq(libc::CLONE_THREAD as u64),
            0,
        )
        .map_err(unavailable)?;
        rules.insert(
            libc::SYS_clone,
            vec![SeccompRule::new(vec![new_process]).map_err(unavailable)?],
        );
    }
    #[cfg(target_arch = "x86_64")]
    for (nr, rule) in rules.clone() {
        // x32 与 x86_64 共用审计架构标记。
        rules.insert(nr | 0x4000_0000, rule);
    }
    let arch = std::env::consts::ARCH.try_into().map_err(unavailable)?;
    SeccompFilter::new(
        rules,
        SeccompAction::Allow,
        SeccompAction::Errno(libc::ENOSYS as u32),
        arch,
    )
    .map_err(unavailable)?
    .try_into()
    .map_err(unavailable)
}

pub(super) fn command(
    policy: &PluginSandboxPolicy,
    program: &str,
    args: &[String],
) -> Result<Command, PluginError> {
    let mut file = tempfile::tempfile().map_err(unavailable)?;
    // bwrap 读取本机字节序的 sock_filter 数组。逐字段写入，无需转换裸指针。
    for insn in filter(policy.allow_subprocess)? {
        file.write_all(&insn.code.to_ne_bytes())
            .and_then(|_| file.write_all(&[insn.jt, insn.jf]))
            .and_then(|_| file.write_all(&insn.k.to_ne_bytes()))
            .map_err(unavailable)?;
    }
    file.rewind().map_err(unavailable)?;
    let mut cmd = Command::new("/usr/bin/bwrap");
    cmd.args(build_linux_bwrap_args(policy, program, args)?)
        .fd_mappings(vec![FdMapping {
            parent_fd: file.into(),
            child_fd: 3,
        }])
        .map_err(unavailable)?;
    Ok(cmd)
}

pub(super) fn probe(policy: &PluginSandboxPolicy) -> Result<bool, PluginError> {
    let output = command(policy, "/bin/true", &[])?
        .env_clear()
        .current_dir("/")
        .stdin(Stdio::null())
        .output()
        .map_err(unavailable)?;
    if !output.status.success() {
        return Err(unavailable(String::from_utf8_lossy(&output.stderr).trim()));
    }
    Ok(true)
}
