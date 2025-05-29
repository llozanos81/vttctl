import logging
from rich.logging import RichHandler
from rich.console import Console

# Initialize a Rich Console for custom styling if needed elsewhere
console = Console()

# Configure the logger
logging.basicConfig(
    level="INFO",
    format="%(message)s",
    datefmt="[%X]",
    handlers=[RichHandler(rich_tracebacks=True, show_path=False, console=console)]
)

logger = logging.getLogger("rich")

# Define color styles for different log levels/types
# These are inspired by the shell script's color usage.
# Rich uses its own markup: https://rich.readthedocs.io/en/latest/markup.html
LOG_COLORS = {
    "info": "green",        # log_begin_msg, log_daemon_msg (general info)
    "daemon": "white",      # log_daemon_msg (more neutral info)
    "warning": "yellow",    # log_warning_msg
    "error": "red",         # log_failure_msg
    "success": "bold green",# For OK messages
    "failure": "bold red",  # For fail messages
    "debug": "dim cyan"
}

def _log(level: str, message: str, *args) -> None:
    """Internal log function to handle colorization."""
    color = LOG_COLORS.get(level.lower(), "white")
    formatted_message = f"[{color}]*{message}[/{color}]"
    if args:
        formatted_message = formatted_message % args
    
    # Use logger's appropriate method based on level string
    if level.lower() == "info" or level.lower() == "daemon" or level.lower() == "success":
        logger.info(formatted_message)
    elif level.lower() == "warning":
        logger.warning(formatted_message)
    elif level.lower() == "error" or level.lower() == "failure":
        logger.error(formatted_message)
    elif level.lower() == "debug":
        logger.debug(formatted_message)
    else: # Default to info if level is unknown
        logger.info(formatted_message)

def log_info(message: str, *args) -> None:
    """Logs an informational message (typically green)."""
    _log("info", message, *args)

def log_daemon_msg(message: str, *args) -> None:
    """Logs a daemon-style informational message (typically white/default)."""
    _log("daemon", message, *args)

def log_warning_msg(message: str, *args) -> None:
    """Logs a warning message (typically yellow)."""
    _log("warning", message, *args)

def log_error_msg(message: str, *args) -> None:
    """Logs an error message (typically red)."""
    _log("error", message, *args)

def log_failure_msg(message: str, *args) -> None:
    """Logs a failure message (typically bold red)."""
    _log("failure", message, *args)

def log_success_msg(message: str, *args) -> None:
    """Logs a success message (typically bold green)."""
    _log("success", message, *args)
    
def log_debug(message: str, *args) -> None:
    """Logs a debug message."""
    _log("debug", message, *args)

def log_end_msg(success: bool) -> None:
    """Logs an OK or fail message based on the success status."""
    if success:
        logger.info(f"[bold green] [OK] [/bold green]")
    else:
        logger.error(f"[bold red] [fail] [/bold red]")

# Example Usage
if __name__ == "__main__":
    log_info("This is an info message from log_info.")
    log_daemon_msg("This is a daemon message.")
    log_warning_msg("This is a warning message.")
    log_error_msg("This is an error message.")
    log_failure_msg("This is a failure message.")
    log_success_msg("Operation completed successfully.")
    log_debug("This is a debug message: %s", "some details")

    log_info("Starting operation...")
    # Simulate an operation
    operation_succeeded = True
    log_end_msg(operation_succeeded)

    log_info("Starting another operation...")
    operation_succeeded = False
    log_end_msg(operation_succeeded)
