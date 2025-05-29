import subprocess
import platform
import socket
import psutil # For CPU count and RAM
import requests # For public IP
import os
import shlex
from typing import Tuple, Optional, Dict, List

from vttctl.utils.logging import log_error_msg, log_debug, log_warning_msg # Added log_warning_msg

IP_IDENT_SERVICE = "https://4.ident.me" # From vttctl.sh

class SystemUtils:
    """
    Provides utility functions for system interactions and information gathering.
    """

    @staticmethod
    def execute_shell_command(command: List[str],
                              cwd: Optional[str] = None,
                              env: Optional[Dict[str, str]] = None,
                              capture_output: bool = True) -> Tuple[int, str, str]:
        """
        Executes a shell command.

        Args:
            command (List[str]): The command and its arguments as a list.
            cwd (Optional[str]): The working directory for the command.
            env (Optional[Dict[str, str]]): Environment variables for the command.
            capture_output (bool): Whether to capture stdout and stderr.

        Returns:
            Tuple[int, str, str]: Return code, stdout, stderr.
        """
        log_debug(f"Executing command: {' '.join(shlex.quote(s) for s in command)}")
        try:
            process = subprocess.run(
                command,
                cwd=cwd,
                env=env,
                capture_output=capture_output,
                text=True,
                check=False  # Don't raise exception for non-zero exit codes here
            )
            stdout = process.stdout.strip() if process.stdout else ""
            stderr = process.stderr.strip() if process.stderr else ""
            log_debug(f"Return code: {process.returncode}")
            if stdout:
                log_debug(f"Stdout: {stdout}")
            if stderr:
                log_debug(f"Stderr: {stderr}")
            return process.returncode, stdout, stderr
        except FileNotFoundError:
            log_error_msg(f"Command not found: {command[0]}")
            return -1, "", f"Command not found: {command[0]}"
        except Exception as e:
            log_error_msg(f"Error executing command '{' '.join(command)}': {e}")
            return -1, "", str(e)

    @staticmethod
    def get_os_info() -> Dict[str, str]:
        """
        Gathers basic OS information.
        Tries to mimic the logic from vttctl.sh for distro detection.
        """
        info: Dict[str, str] = {
            "distro": "N/A",
            "version": "N/A",
            "arch": platform.machine() or "N/A"
        }

        # Try using lsb_release command first, as it's often more accurate
        # Requires lsb_release to be installed.
        returncode_id, stdout_id, _ = SystemUtils.execute_shell_command(["lsb_release", "-si"])
        returncode_rs, stdout_rs, _ = SystemUtils.execute_shell_command(["lsb_release", "-sr"])

        if returncode_id == 0 and stdout_id:
            info["distro"] = stdout_id
        if returncode_rs == 0 and stdout_rs:
            info["version"] = stdout_rs
        
        # Fallback or refinement based on /etc/*-release files if lsb_release failed or was partial
        if info["distro"] == "N/A" or info["version"] == "N/A":
            if os.path.exists("/etc/os-release"):
                try:
                    with open("/etc/os-release", "r") as f:
                        os_release_vars = dict(line.strip().split('=', 1) for line in f if '=' in line)
                        info["distro"] = os_release_vars.get('NAME', 'N/A').strip('"')
                        info["version"] = os_release_vars.get('VERSION_ID', 'N/A').strip('"')
                except Exception as e:
                    log_debug(f"Could not parse /etc/os-release: {e}")
            elif os.path.exists("/etc/redhat-release"): # CentOS/Rocky specific
                _, content, _ = SystemUtils.execute_shell_command(["cat", "/etc/redhat-release"])
                if content:
                    parts = content.split()
                    if len(parts) > 0: info["distro"] = parts[0]
                    if len(parts) > 3 and "release" in content.lower(): # e.g. Rocky Linux release 9.2
                         info["version"] = parts[parts.index("release") + 1] if "release" in parts else "N/A"


        # If still N/A, use platform module as a last resort (less specific)
        if info["distro"] == "N/A":
            system = platform.system()
            if system == "Linux":
                # platform.linux_distribution() is deprecated and removed in Python 3.8+
                # platform.freedesktop_os_release() could be an alternative if available
                info["distro"] = "Linux" # Generic
            else:
                info["distro"] = system
        if info["version"] == "N/A" and platform.release():
             info["version"] = platform.release()


        return info

    @staticmethod
    def get_ip_address_by_gateway() -> Optional[str]:
        """
        Attempts to get the local IP address of the interface used by the default gateway.
        This replicates the logic from vttctl.sh's getIPaddrByGW.
        Note: This can be complex and platform-dependent.
        """
        try:
            # Get default gateway
            ret_gw, gw_line, err_gw = SystemUtils.execute_shell_command(["ip", "route", "show", "default"])
            if ret_gw != 0 or not gw_line:
                log_debug(f"Failed to get default gateway: {err_gw}")
                # Fallback: try to get any non-loopback IP
                s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
                s.connect(("8.8.8.8", 80)) # Doesn't send data
                ip_address = s.getsockname()[0]
                s.close()
                return ip_address

            gateway_ip = ""
            for line in gw_line.splitlines():
                if "default via" in line:
                    parts = line.split()
                    gw_idx = parts.index("via") + 1
                    if gw_idx < len(parts):
                        gateway_ip = parts[gw_idx]
                        break
            
            if not gateway_ip:
                log_debug("Could not parse gateway IP from 'ip route show default'.")
                return None

            # Get interface for that gateway
            ret_if, if_line, err_if = SystemUtils.execute_shell_command(["ip", "route", "get", gateway_ip])
            if ret_if != 0 or not if_line:
                log_debug(f"Failed to get interface for gateway {gateway_ip}: {err_if}")
                return None
            
            interface = ""
            for line in if_line.splitlines(): # Output can be multiline if multiple routes exist
                if "dev" in line:
                    parts = line.split()
                    dev_idx = parts.index("dev") + 1
                    if dev_idx < len(parts):
                        interface = parts[dev_idx]
                        break
            
            if not interface:
                log_debug(f"Could not parse interface from 'ip route get {gateway_ip}'.")
                return None

            # Get IP address for that interface
            ret_ip, ip_lines, err_ip = SystemUtils.execute_shell_command(["ip", "-o", "-4", "addr", "show", "dev", interface])
            if ret_ip != 0 or not ip_lines:
                log_debug(f"Failed to get IP for interface {interface}: {err_ip}")
                return None
            
            for line in ip_lines.splitlines():
                if "inet " in line:
                    parts = line.split()
                    ip_idx = parts.index("inet") + 1
                    if ip_idx < len(parts):
                        return parts[ip_idx].split('/')[0] # Get IP, remove CIDR mask

            log_debug(f"No IPv4 address found for interface {interface}.")
            return None

        except Exception as e:
            log_error_msg(f"Error getting local IP address: {e}")
            return None

    @staticmethod
    def get_public_ip() -> Optional[str]:
        """
        Gets the public IP address using an external service.
        """
        try:
            response = requests.get(IP_IDENT_SERVICE, timeout=5)
            response.raise_for_status()
            return response.text.strip()
        except requests.RequestException as e:
            log_warning_msg(f"Could not retrieve public IP: {e}")
            return None

    @staticmethod
    def is_platform_supported(distro: str, version: str, arch: str) -> str:
        """
        Checks if the current platform (distro, version, arch) is supported,
        not supported, or not tested, based on the lists from vttctl.sh.
        """
        platform_string = f"{distro} {version} {arch}"
        log_debug(f"Checking platform support for: {platform_string}")

        supported = [
            "Ubuntu 22.04 aarch64",
            "Ubuntu 22.04 x86_64",
            "Ubuntu 20.04 x86_64",
            "CentOS 7.9.2009 x86_64", # Note: CentOS 7 is EOL.
            "Rocky 8.8 x86_64", # Example, specific minor versions might vary
            "Rocky 9.2 x86_64", # Example
            "Debian 12 x86_64",
        ]
        # Normalize Rocky version for broader match if needed, e.g. "Rocky 8 x86_64"
        # For now, direct match as per script.

        notsupported = [
            "CentOS 5 x86_64",
            "Debian 11 x86_64", # This was in notsupported in script, might be a specific project constraint
        ]

        if platform_string in supported:
            return "supported"
        
        # Check for partial matches (e.g. "Rocky 8." for any Rocky 8.x)
        for s_plat in supported:
            s_distro, s_ver_arch = s_plat.split(" ", 1)
            s_ver, s_arch = s_ver_arch.rsplit(" ", 1)
            if distro == s_distro and arch == s_arch:
                if version.startswith(s_ver.split('.')[0] + "."): # Match major version
                    if s_ver == version: # Exact match already handled
                        pass
                    elif len(s_ver.split('.')) == 1 and version.startswith(s_ver + "."): # e.g. supported "Rocky 8" matches "Rocky 8.8"
                        return "supported (major version match)"
                    # Add more sophisticated version matching if needed
        
        if platform_string in notsupported:
            return "not supported"

        return "not tested"

    @staticmethod
    def get_cpu_count() -> int:
        """Returns the number of logical CPUs."""
        return psutil.cpu_count(logical=True) or 1

    @staticmethod
    def get_total_ram_gb() -> float:
        """Returns the total physical RAM in GB."""
        try:
            ram_bytes = psutil.virtual_memory().total
            return round(ram_bytes / (1024**3), 2)
        except Exception:
            return 0.0
    
    @staticmethod
    def get_ethernet_interface_for_ip(ip_address: Optional[str]) -> Optional[str]:
        """
        Tries to find the ethernet interface name for a given IP address.
        This replicates part of the logic in vttctl.sh for display purposes.
        """
        if not ip_address:
            return None
        try:
            # This is a bit more involved to do robustly without parsing `ip addr` output directly.
            # `psutil.net_if_addrs()` can provide this.
            for interface, snic_list in psutil.net_if_addrs().items():
                for snic in snic_list:
                    if snic.family == socket.AF_INET and snic.address == ip_address:
                        # Check if it's likely an ethernet interface (common prefixes)
                        if interface.startswith(('en', 'eth', 'em')):
                             return interface
            # Fallback if no direct match or typical ethernet prefix
            # The shell script uses `ip add | grep -B2 ${LOCAL_IP} | grep UP | awk {'print $2'} | awk '{sub(/.$/,"")}1'`
            # This is harder to replicate directly without parsing command output.
            # For now, we'll return None if not found via psutil with common prefixes.
            return None
        except Exception as e:
            log_debug(f"Could not determine ethernet interface for {ip_address}: {e}")
            return None


# Example Usage
if __name__ == "__main__":
    utils = SystemUtils()
    
    print("--- OS Info ---")
    os_info = utils.get_os_info()
    print(f"Distro: {os_info['distro']}")
    print(f"Version: {os_info['version']}")
    print(f"Arch: {os_info['arch']}")

    print("\n--- Platform Support ---")
    support_status = utils.is_platform_supported(os_info['distro'], os_info['version'], os_info['arch'])
    print(f"Platform Support Status: {support_status}")
    print(f"Ubuntu 22.04 x86_64: {utils.is_platform_supported('Ubuntu', '22.04', 'x86_64')}")
    print(f"Debian 11 x86_64: {utils.is_platform_supported('Debian', '11', 'x86_64')}")


    print("\n--- Network Info ---")
    local_ip = utils.get_ip_address_by_gateway()
    print(f"Local IP (by Gateway): {local_ip}")
    if local_ip:
        print(f"Ethernet for {local_ip}: {utils.get_ethernet_interface_for_ip(local_ip)}")
    
    public_ip = utils.get_public_ip()
    print(f"Public IP: {public_ip}")

    print("\n--- System Resources ---")
    print(f"CPU Count: {utils.get_cpu_count()}")
    print(f"Total RAM: {utils.get_total_ram_gb()} GB")

    print("\n--- Shell Command Execution ---")
    ret_code, stdout, stderr = utils.execute_shell_command(["echo", "Hello from Python Subprocess"])
    if ret_code == 0:
        print(f"Echo Command STDOUT: {stdout}")
    else:
        print(f"Echo Command STDERR: {stderr}")

    ret_code, stdout, stderr = utils.execute_shell_command(["ls", "-lah", "/nonexistentpath"])
    print(f"ls non-existent path STDERR: {stderr}")

