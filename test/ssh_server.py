#!/usr/bin/env python3
"""
最小 SSH 测试服务器（仅本地端到端测试用）
- 监听 127.0.0.1:2222
- 密码认证：root / root123
- 登录后发送横幅 + 提示符，回显输入的命令（echo 式）
用法：python test/ssh_server.py
"""
import socket
import sys
import threading

import paramiko

HOST_KEY = paramiko.RSAKey.from_private_key_file(__file__.replace("ssh_server.py", "test_rsa_key"))
HOST, PORT = "127.0.0.1", 2222
USER, PASSWORD = "root", "root123"


class WinHomeSFTP(paramiko.SFTPServerInterface):
    """模拟非 root 服务器的最小 os 实现：
    - realpath(".") 返回进程 CWD 当"主目录"（该目录下没有 /root）
    - list/stat 用真实文件系统（列目录测试够用；打开/写文件未实现）"""

    def canonicalize(self, path):
        if path in (".", ""):
            import os

            return os.getcwd()
        return path

    def _real(self, path):
        import os

        return path

    def list_folder(self, path):
        import os

        p = self._real(path)
        out = []
        for name in os.listdir(p):
            full = os.path.join(p, name)
            try:
                attr = paramiko.SFTPAttributes.from_stat(os.stat(full))
            except OSError:
                continue
            attr.filename = name
            out.append(attr)
        return out

    def stat(self, path):
        import os

        return paramiko.SFTPAttributes.from_stat(os.stat(self._real(path)))

    def lstat(self, path):
        import os

        return paramiko.SFTPAttributes.from_stat(os.lstat(self._real(path)))


class ServerInterface(paramiko.ServerInterface):
    def check_channel_request(self, kind, chanid):
        if kind == "session":
            return paramiko.OPEN_SUCCEEDED
        return paramiko.OPEN_FAILED_ADMINISTRATIVELY_PROHIBITED

    def check_auth_password(self, username, password):
        if username == USER and password == PASSWORD:
            return paramiko.AUTH_SUCCESSFUL
        return paramiko.AUTH_FAILED

    def check_auth_publickey(self, username, key):
        return paramiko.AUTH_FAILED

    def get_allowed_auths(self, username):
        return "password,keyboard-interactive"

    def check_auth_interactive(self, username, submethods):
        return paramiko.AUTH_FAILED

    def check_channel_pty_request(self, channel, term, width, height, pixelwidth, pixelheight, modes):
        return True

    def check_channel_shell_request(self, channel):
        return True

    def check_channel_subsystem_request(self, channel, name):
        # 提供 SFTP 子系统，供文件栏端到端测试
        if name == "sftp":
            # 必须保持引用，否则被 GC 后通道立即关闭（客户端表现为 Garbage packet）
            self._sftp = paramiko.SFTPServer(channel, name, self, sftp_si=WinHomeSFTP)
            self._sftp.start()
            return True
        return False


def handle_client(sock, addr):
    try:
        transport = paramiko.Transport(sock)
        transport.add_server_key(HOST_KEY)
        transport.start_server(server=ServerInterface())
        chan = transport.accept(20)
        if chan is None:
            return
        banner = "Welcome to HiShell test sshd\r\n"
        chan.send(banner)
        chan.send("test$ ")
        buf = b""
        while True:
            data = chan.recv(4096)
            if not data:
                break
            buf += data
            while b"\r" in buf or b"\n" in buf:
                idx = min(
                    buf.index(b"\r") if b"\r" in buf else len(buf),
                    buf.index(b"\n") if b"\n" in buf else len(buf),
                )
                line = buf[:idx].decode(errors="replace")
                buf = buf[idx + 1:]
                if line.strip() == "exit":
                    chan.send("bye\r\n")
                    chan.close()
                    transport.close()
                    return
                if line.strip():
                    chan.send(f"{line}\r\nOK-{line.strip().split()[0]}\r\ntest$ ")
        chan.close()
        transport.close()
    except Exception as e:  # noqa
        print(f"[ssh_server] client {addr} error: {e}", file=sys.stderr)


def main():
    server = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    server.bind((HOST, PORT))
    server.listen(10)
    print(f"[ssh_server] listening on {HOST}:{PORT} (user={USER} password={PASSWORD})", flush=True)
    while True:
        sock, addr = server.accept()
        threading.Thread(target=handle_client, args=(sock, addr), daemon=True).start()


if __name__ == "__main__":
    main()
