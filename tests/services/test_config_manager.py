import os
import shutil
from pathlib import Path
from unittest.mock import patch, mock_open, MagicMock

import pytest
from pydantic import ValidationError

from vttctl.services.config_manager import (
    ConfigManager,
    Settings,
    PROJECT_ROOT as ACTUAL_PROJECT_ROOT,
)


@pytest.fixture
def create_temp_env_files_in_temp_dir(tmp_path: Path) -> Path:
    """
    Creates a temporary .env.example file in tmp_path.
    The .env file can be created or removed by tests as needed.
    Returns tmp_path.
    """
    (tmp_path / ".env.example").write_text("EXAMPLE_KEY_IN_TEMP_EXAMPLE_DOT_ENV=value\n")
    return tmp_path


def test_config_manager_initialization_default(create_temp_env_files_in_temp_dir: Path):
    """Test ConfigManager initialization with no .env file and no .env.example."""
    temp_dir = create_temp_env_files_in_temp_dir
    temp_dot_env = temp_dir / ".env"
    temp_dot_env_example = temp_dir / ".env.example"
    
    if temp_dot_env.exists(): os.remove(temp_dot_env)
    if temp_dot_env_example.exists(): os.remove(temp_dot_env_example) # Fixture creates it

    with patch('vttctl.services.config_manager.ENV_FILE', temp_dot_env), \
         patch('vttctl.services.config_manager.ENV_EXAMPLE_FILE', temp_dot_env_example):
        manager = ConfigManager()
        settings = manager.get_settings()
        assert settings.DEFAULT_VER is None
        assert settings.VTT_HOME == str(ACTUAL_PROJECT_ROOT)

def test_config_manager_loads_from_env_file(create_temp_env_files_in_temp_dir: Path):
    """Test that ConfigManager loads settings from a .env file."""
    temp_dir = create_temp_env_files_in_temp_dir
    temp_dot_env = temp_dir / ".env"
    temp_dot_env_example = temp_dir / ".env.example"
    
    with open(temp_dot_env, "w") as f:
        f.write("DEFAULT_VER=11.315\n")
        f.write("HOSTNAME=testhost\n")
        f.write("VTT_HOME=/custom/vtt/home\n")

    # Ensure .env.example does not interfere if it exists from fixture
    if temp_dot_env_example.exists(): os.remove(temp_dot_env_example)

    with patch('vttctl.services.config_manager.ENV_FILE', temp_dot_env), \
         patch('vttctl.services.config_manager.ENV_EXAMPLE_FILE', temp_dot_env_example):
        manager = ConfigManager() # ConfigManager will use the real .exists() on temp_dot_env
        settings = manager.get_settings()
        assert settings.DEFAULT_VER == "11.315"
        assert settings.HOSTNAME == "testhost"
        assert settings.VTT_HOME == "/custom/vtt/home"

    if temp_dot_env.exists():
        os.remove(temp_dot_env)


def test_config_manager_derives_fqdn_and_web_proto(create_temp_env_files_in_temp_dir: Path):
    """Test FQDN and WEB_PROTO derivation."""
    temp_dir = create_temp_env_files_in_temp_dir
    temp_dot_env = temp_dir / ".env"
    temp_dot_env_example = temp_dir / ".env.example"

    with open(temp_dot_env, "w") as f:
        f.write("HOSTNAME=myfoundry\n")
        f.write("DOMAIN=example.com\n")
        f.write("SSL_ENABLED=true\n")
    
    if temp_dot_env_example.exists(): os.remove(temp_dot_env_example)

    with patch('vttctl.services.config_manager.ENV_FILE', temp_dot_env), \
         patch('vttctl.services.config_manager.ENV_EXAMPLE_FILE', temp_dot_env_example):
        manager = ConfigManager()
        settings = manager.get_settings()
        assert settings.FQDN == "myfoundry.example.com"
        assert settings.WEB_PROTO == "https"

    with open(temp_dot_env, "w") as f:
        f.write("HOSTNAME=anotherhost\n")
        f.write("DOMAIN=site.org\n")
        f.write("SSL_ENABLED=false\n")
    
    with patch('vttctl.services.config_manager.ENV_FILE', temp_dot_env), \
         patch('vttctl.services.config_manager.ENV_EXAMPLE_FILE', temp_dot_env_example):
        manager = ConfigManager()
        settings = manager.get_settings()
        assert settings.FQDN == "anotherhost.site.org"
        assert settings.WEB_PROTO == "http"
            
    if temp_dot_env.exists():
        os.remove(temp_dot_env)


@patch('vttctl.services.config_manager.shutil.copy')
def test_config_manager_handles_missing_env_file_copies_example(
    mock_shutil_copy: MagicMock,
    create_temp_env_files_in_temp_dir: Path,
    capsys
):
    """Test that .env.example is copied if .env is missing."""
    temp_dir = create_temp_env_files_in_temp_dir
    temp_env_file_path = temp_dir / ".env"
    temp_env_example_file_path = temp_dir / ".env.example" # Created by fixture

    if temp_env_file_path.exists(): # Ensure .env does not exist
        os.remove(temp_env_file_path)
    assert temp_env_example_file_path.exists() # Verify fixture created it

    # This side effect will make shutil.copy actually perform the copy
    mock_shutil_copy.side_effect = lambda src, dest: shutil.copyfile(str(src), str(dest))

    with patch('vttctl.services.config_manager.ENV_FILE', temp_env_file_path), \
         patch('vttctl.services.config_manager.ENV_EXAMPLE_FILE', temp_env_example_file_path):
        manager = ConfigManager() # Will call real .exists() on the patched Path objects

    captured = capsys.readouterr()
    mock_shutil_copy.assert_called_once_with(temp_env_example_file_path, temp_env_file_path)
    assert temp_env_file_path.exists() # Verify the copy happened
    assert f"Copied '{str(temp_env_example_file_path)}' to '{str(temp_env_file_path)}'" in captured.out


def test_config_manager_handles_missing_env_and_example_files(
    create_temp_env_files_in_temp_dir: Path, 
    capsys
):
    """Test behavior when both .env and .env.example are missing."""
    temp_dir = create_temp_env_files_in_temp_dir
    temp_env_file_path = temp_dir / ".env"
    temp_env_example_file_path = temp_dir / ".env.example"

    if temp_env_file_path.exists(): os.remove(temp_env_file_path)
    if temp_env_example_file_path.exists(): os.remove(temp_env_example_file_path) # Fixture creates it

    with patch('vttctl.services.config_manager.ENV_FILE', temp_env_file_path), \
         patch('vttctl.services.config_manager.ENV_EXAMPLE_FILE', temp_env_example_file_path):
        manager = ConfigManager()
    
    captured = capsys.readouterr()
    assert not temp_env_file_path.exists() 
    assert f"Warning: Configuration file '{str(temp_env_file_path)}' not found." in captured.out
    assert f"'{str(temp_env_example_file_path)}' not found. Please create a '.env' file manually." in captured.out


def test_config_manager_path_helpers(
    create_temp_env_files_in_temp_dir: Path
):
    """Test path helper methods."""
    temp_dir = create_temp_env_files_in_temp_dir
    vtt_home_val = str(temp_dir / "my_vtt_home")
    
    temp_dot_env_path = temp_dir / ".env"
    # .env.example is created by the fixture at temp_dir / ".env.example"
    temp_dot_env_example_path = temp_dir / ".env.example"

    # Part 1: Test VTT_HOME loaded from .env
    with open(temp_dot_env_path, "w") as f:
        f.write(f"VTT_HOME={vtt_home_val}\n")
    
    # Ensure .env.example (from fixture) does not interfere for this part.
    # If it exists, ConfigManager might try to copy it if .env was seen as not existing.
    # For this part, we want .env to exist and be read.
    if temp_dot_env_example_path.exists():
        os.remove(temp_dot_env_example_path) # Remove it to ensure only .env is considered

    with patch('vttctl.services.config_manager.ENV_FILE', temp_dot_env_path), \
         patch('vttctl.services.config_manager.ENV_EXAMPLE_FILE', temp_dot_env_example_path): # Patch to avoid issues if it were present
        # ConfigManager will now use temp_dot_env_path.exists() which checks the actual file
        manager = ConfigManager()

    assert manager.get_vtt_home() == Path(vtt_home_val)
    assert manager.get_backup_home() == Path(vtt_home_val) / "backups" / "FoundryVTT"
    assert manager.get_downloads_dir() == Path(vtt_home_val) / "downloads"

    # Clean up for Part 2
    if temp_dot_env_path.exists():
        os.remove(temp_dot_env_path)
    # Restore .env.example if fixture is expected to provide it for other tests or re-runs
    # (though pytest fixtures are typically setup per test)
    # For this test, ensure it's not there for the "default" scenario.
    if temp_dot_env_example_path.exists():
        os.remove(temp_dot_env_example_path)


    # Part 2: Test default VTT_HOME when .env is missing and VTT_HOME not in os.environ
    # Ensure .env and .env.example do not exist in temp_dir for ConfigManager to use defaults
    assert not temp_dot_env_path.exists()
    assert not temp_dot_env_example_path.exists()

    # Clean up VTT_HOME from os.environ if it was set by a previous load_dotenv call
    # from ConfigManager in Part 1. Pydantic settings also read from os.environ.
    original_vtt_home_env = os.environ.pop("VTT_HOME", None)

    try:
        with patch('vttctl.services.config_manager.ENV_FILE', temp_dot_env_path), \
             patch('vttctl.services.config_manager.ENV_EXAMPLE_FILE', temp_dot_env_example_path):
            # ConfigManager will see that temp_dot_env_path and temp_dot_env_example_path do not exist
            manager_default = ConfigManager()

        assert manager_default.get_vtt_home() == Path(ACTUAL_PROJECT_ROOT)
        assert manager_default.get_backup_home() == Path(ACTUAL_PROJECT_ROOT) / "backups" / "FoundryVTT"
        assert manager_default.get_downloads_dir() == Path(ACTUAL_PROJECT_ROOT) / "downloads"
    finally:
        # Restore os.environ if VTT_HOME was originally there
        if original_vtt_home_env is not None:
            os.environ["VTT_HOME"] = original_vtt_home_env
        # Recreate .env.example as the fixture `create_temp_env_files_in_temp_dir` is expected to provide it
        # This is generally not necessary due to test isolation but can prevent surprises if state leaks.
        (temp_dir / ".env.example").write_text("EXAMPLE_KEY_IN_TEMP_EXAMPLE_DOT_ENV=value\n")


# ... other tests ...
