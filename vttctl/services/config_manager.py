import os
import shutil
from pathlib import Path
from typing import Optional, List

from pydantic_settings import BaseSettings, SettingsConfigDict
from dotenv import load_dotenv

# Determine the project root directory (where .env and .env.example would be)
# This assumes config_manager.py is in vttctl/services/
PROJECT_ROOT = Path(__file__).resolve().parent.parent.parent
ENV_FILE = PROJECT_ROOT / ".env"
ENV_EXAMPLE_FILE = PROJECT_ROOT / ".env.example"


class Settings(BaseSettings):
    """
    Application settings loaded from .env file and environment variables.
    Pydantic will automatically read environment variables and .env file.
    Field names are case-insensitive.
    """
    # Variables from vttctl.sh and PRD
    # Docker and VTT specific
    DEFAULT_VER: Optional[str] = None
    HOSTNAME: Optional[str] = "localhost"
    DOMAIN: Optional[str] = "local"
    SSL_ENABLED: bool = False
    NGINX_PROD_PORT: int = 30000  # Default from common FoundryVTT setups
    DEV_ENABLED: bool = False
    PUBLIC_PROD_PORT: int = 30000 # Often same as NGINX_PROD_PORT unless behind another proxy

    # Paths - these might be better constructed dynamically or passed if needed
    VTT_HOME: str = str(PROJECT_ROOT) # Defaulting to project root
    TMP_DIR: str = "/tmp"

    # Backup settings
    BACKUP_REFRESH: int = 300000 # 5 minutes in milliseconds

    # System settings derived in script, not typically from .env
    FQDN: Optional[str] = None # Will be derived
    WEB_PROTO: Optional[str] = None # Will be derived

    # For Pydantic to load from .env file
    model_config = SettingsConfigDict(env_file=str(ENV_FILE), extra='ignore')


class ConfigManager:
    """
    Manages application configuration using Pydantic and python-dotenv.
    """
    def __init__(self) -> None:
        """
        Initializes the ConfigManager and loads settings.
        """
        if not ENV_FILE.exists():
            self.handle_missing_env_file()
        
        load_dotenv(dotenv_path=ENV_FILE, override=True)
        self.settings = Settings()

        # Derive FQDN and WEB_PROTO after loading settings
        # Now these can be set as they are defined fields in the Settings model
        self.settings.FQDN = f"{self.settings.HOSTNAME}.{self.settings.DOMAIN}" if self.settings.HOSTNAME and self.settings.DOMAIN else self.settings.DOMAIN or self.settings.HOSTNAME or "localhost"
        self.settings.WEB_PROTO = "https" if self.settings.SSL_ENABLED else "http"


    def get_settings(self) -> Settings:
        """
        Returns the loaded application settings.

        Returns:
            Settings: The application settings object.
        """
        return self.settings

    def handle_missing_env_file(self) -> None:
        """
        Handles the case where the .env file is missing.
        As per PRD UC-001, this might be called by the 'validate' command.
        For now, it will attempt to copy from .env.example if it exists.
        """
        print(f"Warning: Configuration file '{ENV_FILE}' not found.")
        if ENV_EXAMPLE_FILE.exists():
            try:
                shutil.copy(ENV_EXAMPLE_FILE, ENV_FILE)
                print(f"Copied '{ENV_EXAMPLE_FILE}' to '{ENV_FILE}'. Please review and update it.")
            except Exception as e:
                print(f"Error copying '{ENV_EXAMPLE_FILE}' to '{ENV_FILE}': {e}")
                print("Please create a '.env' file manually.")
        else:
            print(f"'{ENV_EXAMPLE_FILE}' not found. Please create a '.env' file manually.")
            # In a real scenario, the validate command might create a default .env
            # or guide the user more actively.

    def get_vtt_home(self) -> Path:
        """Returns the VTT_HOME path."""
        return Path(self.settings.VTT_HOME)

    def get_backup_home(self) -> Path:
        """Returns the path to the backups/FoundryVTT directory."""
        return self.get_vtt_home() / "backups" / "FoundryVTT"

    def get_downloads_dir(self) -> Path:
        """Returns the path to the downloads directory."""
        return self.get_vtt_home() / "downloads"

# Example usage (optional, for testing this module directly)
if __name__ == "__main__":
    # Create a dummy .env file for testing
    if not ENV_FILE.exists():
        with open(ENV_FILE, "w") as f:
            f.write("DEFAULT_VER=11.315\n")
            f.write("HOSTNAME=myfoundry\n")
            f.write("DOMAIN=example.com\n")
            f.write("NGINX_PROD_PORT=8080\n")

    manager = ConfigManager()
    settings = manager.get_settings()
    print(f"Default Version: {settings.DEFAULT_VER}")
    print(f"FQDN: {settings.FQDN}")
    print(f"Web Protocol: {settings.WEB_PROTO}")
    print(f"Nginx Prod Port: {settings.NGINX_PROD_PORT}")
    print(f"VTT Home: {settings.VTT_HOME}")
    print(f"Backup Home: {manager.get_backup_home()}")

    # Clean up dummy .env if it was created by this test
    # if ENV_FILE.exists() and "DEFAULT_VER=11.315" in ENV_FILE.read_text():
    #     os.remove(ENV_FILE)
