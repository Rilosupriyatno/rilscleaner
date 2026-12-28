//! Port TCP yang sedang didengarkan, per proses.

use std::collections::{BTreeSet, HashMap};

/// Port listen per PID, terurut tanpa duplikat. Proses yang tidak boleh
/// diperiksa (milik user lain) tidak ikut. Kosong bila sistem gagal membaca.
pub fn listening() -> HashMap<u32, Vec<u16>> {
    read().unwrap_or_default()
}

#[cfg(target_os = "macos")]
fn read() -> Option<HashMap<u32, Vec<u16>>> {
    let args = ["-iTCP", "-sTCP:LISTEN", "-nP", "-FpPn"];
    crate::util::output_of("/usr/sbin/lsof", &args, crate::util::TOOL_TIMEOUT)
        .map(|out| parse_lsof(&out))
}

#[cfg(windows)]
fn read() -> Option<HashMap<u32, Vec<u16>>> {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let netstat = format!(r"{root}\System32\netstat.exe");
    crate::util::output_of(&netstat, &["-ano"], crate::util::TOOL_TIMEOUT)
        .map(|out| parse_netstat(&out))
}

#[cfg(not(any(target_os = "macos", windows)))]
fn read() -> Option<HashMap<u32, Vec<u16>>> {
    let table: String = ["/proc/net/tcp", "/proc/net/tcp6"]
        .iter()
        .filter_map(|path| std::fs::read_to_string(path).ok())
        .collect();
    Some(parse_proc_net_tcp(&table, &socket_owners()))
}

/// Pemilik tiap inode socket. Socket yang diwariskan ke anak dicatat pada PID
/// terkecil, biasanya proses yang membukanya.
#[cfg(not(any(target_os = "macos", windows)))]
fn socket_owners() -> HashMap<u64, u32> {
    let mut owners: HashMap<u64, u32> = HashMap::new();
    for process in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Some(pid) = process.file_name().to_str().and_then(|n| n.parse().ok()) else {
            continue;
        };
        let fds = std::fs::read_dir(process.path().join("fd"));
        for fd in fds.into_iter().flatten().flatten() {
            let inode = std::fs::read_link(fd.path()).ok().and_then(|target| {
                let inode = target.to_str()?.strip_prefix("socket:[")?;
                inode.strip_suffix(']')?.parse().ok()
            });
            if let Some(inode) = inode {
                let owner = owners.entry(inode).or_insert(pid);
                *owner = pid.min(*owner);
            }
        }
    }
    owners
}

/// Keluaran `lsof -FpPn`: baris `p<pid>` diikuti baris `n<alamat>:<port>`.
pub fn parse_lsof(out: &str) -> HashMap<u32, Vec<u16>> {
    let mut pid = None;
    group(out.lines().filter_map(|line| {
        if let Some(value) = line.strip_prefix('p') {
            pid = value.parse().ok();
        }
        let address = line.strip_prefix('n').filter(|a| !a.contains("->"))?;
        Some((pid?, port_of(address)?))
    }))
}

/// Isi /proc/net/tcp dan/atau tcp6; `0A` adalah status LISTEN.
pub fn parse_proc_net_tcp(tcp: &str, inode_to_pid: &HashMap<u64, u32>) -> HashMap<u32, Vec<u16>> {
    group(tcp.lines().filter_map(|line| {
        let fields: Vec<_> = line.split_whitespace().collect();
        if *fields.get(3)? != "0A" {
            return None;
        }
        let (_, port) = fields[1].rsplit_once(':')?;
        let inode = fields.get(9)?.parse().ok()?;
        Some((
            *inode_to_pid.get(&inode)?,
            u16::from_str_radix(port, 16).ok()?,
        ))
    }))
}

/// Keluaran `netstat -ano`. Nama status diterjemahkan sesuai bahasa Windows,
/// jadi LISTENING dikenali dari port lawan 0.
pub fn parse_netstat(out: &str) -> HashMap<u32, Vec<u16>> {
    group(out.lines().filter_map(|line| {
        let fields: Vec<_> = line.split_whitespace().collect();
        let ["TCP", local, remote, .., pid] = fields[..] else {
            return None;
        };
        let listening = port_of(remote)? == 0;
        listening.then_some((pid.parse().ok()?, port_of(local)?))
    }))
}

fn port_of(address: &str) -> Option<u16> {
    address.rsplit_once(':')?.1.parse().ok()
}

fn group(pairs: impl Iterator<Item = (u32, u16)>) -> HashMap<u32, Vec<u16>> {
    let mut ports: HashMap<u32, BTreeSet<u16>> = HashMap::new();
    for (pid, port) in pairs {
        ports.entry(pid).or_default().insert(port);
    }
    ports
        .into_iter()
        .map(|(pid, ports)| (pid, ports.into_iter().collect()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lsof_groups_ports_by_pid() {
        let out = "p123\nf11\nPTCP\nn*:5173\nf12\nPTCP\nn[::1]:5173\nf13\nPTCP\nn127.0.0.1:3000\n\
                   p456\nf4\nPTCP\nn[fe80::1]:8080\n";
        let ports = parse_lsof(out);
        assert_eq!(ports[&123], [3000, 5173]);
        assert_eq!(ports[&456], [8080]);
        assert_eq!(ports.len(), 2);
    }

    #[test]
    fn lsof_ignores_connections_and_garbage() {
        let out = "n*:1\npabc\nn*:2\np7\nn127.0.0.1:50000->1.2.3.4:443\nn*:*\nn*:99999\n";
        assert!(parse_lsof(out).is_empty());
        assert!(parse_lsof("").is_empty());
    }

    #[test]
    fn proc_net_tcp_keeps_listening_sockets_with_known_pid() {
        let header = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n";
        let tail = "00000000:00000000 00:00000000 00000000  1000        0";
        let tcp = format!(
            "{header}\
             \x20  0: 0100007F:0BB8 00000000:0000 0A {tail} 111 1 0000000000000000 100 0 0 10 0\n\
             \x20  1: 0100007F:0BB9 0100007F:1F90 01 {tail} 222 1 0000000000000000 20 4 30 10 -1\n\
             \x20  2: 00000000:1F90 00000000:0000 0A {tail} 333 1 0000000000000000 100 0 0 10 0\n\
             {header}\
             \x20  0: 00000000000000000000000000000000:1435 00000000000000000000000000000000:0000 0A {tail} 444 1 0000000000000000 100 0 0 10 0\n"
        );
        let pids = HashMap::from([(111, 10), (222, 10), (444, 10)]);
        let ports = parse_proc_net_tcp(&tcp, &pids);
        assert_eq!(ports, HashMap::from([(10, vec![3000, 5173])]));
    }

    #[test]
    fn netstat_keeps_listening_tcp() {
        let out = "\r\nActive Connections\r\n\r\n\
            \x20 Proto  Local Address          Foreign Address        State           PID\r\n\
            \x20 TCP    0.0.0.0:8080           0.0.0.0:0              LISTENING       4567\r\n\
            \x20 TCP    127.0.0.1:3000         0.0.0.0:0              LISTENING       4567\r\n\
            \x20 TCP    127.0.0.1:50000        127.0.0.1:3000         ESTABLISHED     99\r\n\
            \x20 TCP    [::]:8080              [::]:0                 LISTENING       4567\r\n\
            \x20 UDP    0.0.0.0:5353           *:*                                    77\r\n";
        let ports = parse_netstat(out);
        assert_eq!(ports, HashMap::from([(4567, vec![3000, 8080])]));
    }

    /// Nama status diterjemahkan di Windows non-Inggris.
    #[test]
    fn netstat_does_not_depend_on_language() {
        let out = "  TCP    0.0.0.0:135    0.0.0.0:0    ABH\u{fffd}REN    1032\r\n";
        assert_eq!(parse_netstat(out)[&1032], [135]);
    }

    #[test]
    fn listening_sees_own_socket() {
        let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = socket.local_addr().unwrap().port();
        let ports = listening();
        assert!(ports[&std::process::id()].contains(&port));
    }
}
