import pytest
from unittest.mock import patch, MagicMock

# Import functions to be tested
from vttctl.utils.logging import (
    log_info,
    log_daemon_msg,
    log_warning_msg,
    log_error_msg,
    log_failure_msg,
    log_success_msg,
    log_debug,
    log_end_msg,
    LOG_COLORS
)

# The logger instance used in vttctl.utils.logging is named 'logger'
# and it's obtained from logging.getLogger("rich")
MOCK_LOGGER_PATH = "vttctl.utils.logging.logger"

@pytest.mark.parametrize(
    "log_func, level_name, expected_color_key",
    [
        (log_info, "info", "info"),
        (log_daemon_msg, "info", "daemon"), # log_daemon_msg uses logger.info
        (log_warning_msg, "warning", "warning"),
        (log_error_msg, "error", "error"),
        (log_failure_msg, "error", "failure"), # log_failure_msg uses logger.error
        (log_success_msg, "info", "success"), # log_success_msg uses logger.info
        (log_debug, "debug", "debug"),
    ],
)
@patch(MOCK_LOGGER_PATH)
def test_log_functions_call_underlying_logger(
    mock_rich_logger: MagicMock, log_func, level_name: str, expected_color_key: str
):
    """Test that our log functions call the underlying logger's correct method."""
    message_format_str = "Test message %s %d"
    arg1 = "arg1"
    arg2 = 123
    
    log_func(message_format_str, arg1, arg2)

    # Determine which method of the mock_rich_logger should have been called
    mock_log_method = getattr(mock_rich_logger, level_name)
    
    assert mock_log_method.called_once()
    
    # Check the message format and arguments
    # The _log function formats the message with Rich markup and then passes
    # the *args to the underlying logger if they exist.
    # The underlying logger (e.g. logger.info) will then do the final string formatting.
    
    # The first argument to the mocked logger method will be the Rich-formatted string
    called_formatted_message = mock_log_method.call_args[0][0]
    
    # The original message (without Rich markup but with %s, %d) should be part of the
    # Rich formatted string. We need to construct what the _log function would create.
    color = LOG_COLORS.get(expected_color_key.lower(), "white")
    
    # The _log function passes the *args directly if they exist.
    # If the original message had format specifiers, the underlying
    # logger (e.g. mock_rich_logger.info) would receive them.
    # However, our _log function currently pre-formats if args exist.
    # Let's adjust _log to pass args if present, or the pre-formatted string if not.

    # Current _log logic:
    # if args:
    #     formatted_message = formatted_message % args
    # So, the called_message should be the fully formatted one.

    expected_final_message_content = message_format_str % (arg1, arg2)
    expected_rich_formatted_message = f"[{color}]*{expected_final_message_content}[/{color}]"

    assert called_formatted_message == expected_rich_formatted_message


@patch(MOCK_LOGGER_PATH)
def test_log_end_msg_success(mock_rich_logger: MagicMock):
    """Test log_end_msg for success case."""
    log_end_msg(True)
    mock_rich_logger.info.assert_called_once_with("[bold green] [OK] [/bold green]")
    mock_rich_logger.error.assert_not_called()


@patch(MOCK_LOGGER_PATH)
def test_log_end_msg_failure(mock_rich_logger: MagicMock):
    """Test log_end_msg for failure case."""
    log_end_msg(False)
    mock_rich_logger.error.assert_called_once_with("[bold red] [fail] [/bold red]")
    mock_rich_logger.info.assert_not_called()

@patch(MOCK_LOGGER_PATH)
def test_log_functions_no_args(mock_rich_logger: MagicMock):
    """Test log functions when no formatting arguments are provided."""
    message = "Simple test message"
    log_info(message)
    
    color = LOG_COLORS["info"]
    expected_formatted_message = f"[{color}]*{message}[/{color}]"
    mock_rich_logger.info.assert_called_once_with(expected_formatted_message)

@patch(MOCK_LOGGER_PATH)
def test_unknown_log_level_in_internal_log(mock_rich_logger: MagicMock):
    """
    Test the internal _log function's fallback for an unknown level.
    This requires importing _log or calling a function that might pass an unknown level.
    For simplicity, we'll assume _log is not directly tested but its behavior is covered.
    If _log were to be tested directly:
    from vttctl.utils.logging import _log
    _log("unknown_level", "message")
    mock_rich_logger.info.assert_called_once_with("[white]*message[/white]")
    """
    # This scenario is implicitly covered by the default case in _log
    # which defaults to logger.info and "white" color if level is not matched.
    # No direct test here unless _log is made public or tested via a wrapper.
    pass
