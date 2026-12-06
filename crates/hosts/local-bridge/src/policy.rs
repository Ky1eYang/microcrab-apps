//! Explicit startup restrictions; these gates are not an OS process sandbox.
use microcrab_host_api::{NetPolicy, NetRule};
use microcrab_host_local::ResourceLimits;
use microcrab_host_protocol::{ErrorCode, HostRequest, WireError};

#[derive(Clone, Debug, Default)]
pub struct BridgePolicy {
    /// OS-level CPU, logical-core, and memory constraints for spawned processes.
    pub resource_limits: ResourceLimits,
    /// Deprecated no-op retained for CLI compatibility; filesystem permissions rely on OS ACLs.
    pub unrestricted_fs: bool,
    pub read_only: bool,
    pub no_process: bool,
    pub no_net: bool,
    pub allowed_net: Vec<NetRule>,
}
impl BridgePolicy {
    pub(crate) fn net_policy(&self) -> NetPolicy {
        if self.no_net {
            NetPolicy::disabled()
        } else {
            NetPolicy {
                allow_outbound: self.allowed_net.clone(),
                ..NetPolicy::default()
            }
        }
    }

    pub(crate) fn check(&self, request: &HostRequest) -> Result<(), WireError> {
        let reason = match request {
            HostRequest::Write(_)
            | HostRequest::CachePoint(_)
            | HostRequest::Mutate(_)
            | HostRequest::PreflightMutations { .. }
            | HostRequest::FsWrite { .. }
            | HostRequest::FsFsync { .. }
            | HostRequest::FsMkdir { .. }
            | HostRequest::FsRename { .. }
            | HostRequest::FsRemove { .. }
            | HostRequest::FsCreateTemp { .. }
            | HostRequest::FsAtomicWrite { .. }
                if self.read_only =>
            {
                Some("read-only bridge: filesystem writes and cache-point creation are disabled")
            }
            HostRequest::FsOpen { options, .. }
                if self.read_only
                    && (options.write
                        || options.create
                        || options.truncate
                        || options.append
                        || options.exclusive) =>
            {
                Some("read-only bridge: mutable file open is disabled")
            }
            HostRequest::ShellLaunch(_) | HostRequest::ProcessSpawn(_)
                if self.read_only || self.no_process =>
            {
                Some("bridge startup policy disables process launch")
            }
            HostRequest::NetResolve { .. }
            | HostRequest::NetConnectTcp { .. }
            | HostRequest::NetListenTcp { .. }
            | HostRequest::NetAccept { .. }
            | HostRequest::NetRead { .. }
            | HostRequest::NetWrite { .. }
            | HostRequest::NetCloseSocket { .. }
            | HostRequest::NetCloseListener { .. }
            | HostRequest::NetBindUdp { .. }
            | HostRequest::NetSendTo { .. }
            | HostRequest::NetRecvFrom { .. }
            | HostRequest::NetCloseUdp { .. }
                if self.no_net =>
            {
                Some("bridge startup policy disables network primitives")
            }
            _ => None,
        };
        match reason {
            Some(reason) => Err(WireError::new(ErrorCode::Denied, reason).with_cause(
                microcrab_host_protocol::HostCause::from_public_reason(reason),
            )),
            None => Ok(()),
        }
    }
    pub(crate) fn capability(&self, name: &str) -> bool {
        match name {
            "write"
            | "cache_point"
            | "file_mutation"
            | "filesystem.write"
            | "filesystem.fsync"
            | "filesystem.mkdir"
            | "filesystem.rename"
            | "filesystem.remove"
            | "filesystem.create-temp"
            | "filesystem.atomic-write" => !self.read_only,
            "shell" | "shell.launch" | "process" | "process.spawn" => {
                !self.read_only && !self.no_process
            }
            "net"
            | "net.resolve"
            | "net.connect-tcp"
            | "net.listen-tcp"
            | "net.accept"
            | "net.read"
            | "net.write"
            | "net.close-socket"
            | "net.close-listener"
            | "net.bind-udp"
            | "net.send-to"
            | "net.recv-from"
            | "net.close-udp" => !self.no_net,
            _ => true,
        }
    }
}
