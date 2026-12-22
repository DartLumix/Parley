#include "flutter_window.h"

#include <flutter/standard_method_codec.h>

#include <optional>
#include <string>
#include <variant>

#include "flutter/generated_plugin_registrant.h"
#include "resource.h"

namespace {

// Notification-area callback: Shell_NotifyIcon sends balloon clicks here.
constexpr UINT kTrayCallbackMessage = WM_APP + 1;

// Flutter's standard codec gives strings to the runner as UTF-8; the
// Win32 notification structure takes UTF-16, so a name with an accent or
// an emoji does not turn into mojibake in the banner.
std::wstring WideFromUtf8(const std::string& utf8) {
  if (utf8.empty()) {
    return std::wstring();
  }
  const int length =
      MultiByteToWideChar(CP_UTF8, 0, utf8.c_str(), -1, nullptr, 0);
  if (length <= 0) {
    return std::wstring();
  }
  std::wstring wide(static_cast<size_t>(length), L'\0');
  MultiByteToWideChar(CP_UTF8, 0, utf8.c_str(), -1, wide.data(), length);
  wide.resize(static_cast<size_t>(length) - 1);
  return wide;
}

std::wstring ArgumentString(const flutter::EncodableMap& args,
                            const char* key) {
  const auto it = args.find(flutter::EncodableValue(key));
  if (it == args.end()) {
    return std::wstring();
  }
  const auto* text = std::get_if<std::string>(&it->second);
  return text == nullptr ? std::wstring() : WideFromUtf8(*text);
}

std::string ArgumentUtf8(const flutter::EncodableMap& args, const char* key) {
  const auto it = args.find(flutter::EncodableValue(key));
  if (it == args.end()) {
    return std::string();
  }
  const auto* text = std::get_if<std::string>(&it->second);
  return text == nullptr ? std::string() : *text;
}

}  // namespace

FlutterWindow::FlutterWindow(const flutter::DartProject& project)
    : project_(project) {}

FlutterWindow::~FlutterWindow() {}

bool FlutterWindow::OnCreate() {
  if (!Win32Window::OnCreate()) {
    return false;
  }

  RECT frame = GetClientArea();

  // The size here must match the window dimensions to avoid unnecessary surface
  // creation / destruction in the startup path.
  flutter_controller_ = std::make_unique<flutter::FlutterViewController>(
      frame.right - frame.left, frame.bottom - frame.top, project_);
  // Ensure that basic setup of the controller was successful.
  if (!flutter_controller_->engine() || !flutter_controller_->view()) {
    return false;
  }
  RegisterPlugins(flutter_controller_->engine());
  SetChildContent(flutter_controller_->view()->GetNativeWindow());

  // The same method names the GTK runner serves (linux/runner/
  // my_application.cc). The page itself covers the window already; this
  // channel is what makes the fullscreen button take the WINDOW out of
  // the desktop, not just draw a page over it.
  window_channel_ =
      std::make_unique<flutter::MethodChannel<flutter::EncodableValue>>(
          flutter_controller_->engine()->messenger(), "parley/window",
          &flutter::StandardMethodCodec::GetInstance());
  window_channel_->SetMethodCallHandler(
      [this](const flutter::MethodCall<flutter::EncodableValue>& call,
             std::unique_ptr<flutter::MethodResult<flutter::EncodableValue>>
                 result) {
        const std::string& method = call.method_name();
        HWND hwnd = GetHandle();
        if (method == "setFullscreen") {
          bool on = false;
          if (const auto* value =
                  std::get_if<bool>(call.arguments())) {
            on = *value;
          }
          SetFullscreen(on);
          result->Success(flutter::EncodableValue(fullscreen_));
        } else if (method == "minimize") {
          ShowWindow(hwnd, SW_MINIMIZE);
          result->Success(flutter::EncodableValue(true));
        } else if (method == "toggleMaximize") {
          if (IsZoomed(hwnd)) {
            ShowWindow(hwnd, SW_RESTORE);
          } else {
            ShowWindow(hwnd, SW_MAXIMIZE);
          }
          result->Success(flutter::EncodableValue(IsZoomed(hwnd) != 0));
        } else if (method == "close") {
          PostMessage(hwnd, WM_CLOSE, 0, 0);
          result->Success(flutter::EncodableValue(true));
        } else if (method == "startDrag") {
          // The native frame already drags. The custom title bar (the
          // caller of this) is Linux-only.
          result->Success(flutter::EncodableValue(false));
        } else {
          result->NotImplemented();
        }
      });

  notifications_channel_ =
      std::make_unique<flutter::MethodChannel<flutter::EncodableValue>>(
          flutter_controller_->engine()->messenger(), "parley/notifications",
          &flutter::StandardMethodCodec::GetInstance());
  notifications_channel_->SetMethodCallHandler(
      [this](const flutter::MethodCall<flutter::EncodableValue>& call,
             std::unique_ptr<flutter::MethodResult<flutter::EncodableValue>>
                 result) {
        const bool offer = call.method_name() == "shareAudio";
        if (call.method_name() != "notify" && call.method_name() != "chat" &&
            !offer) {
          result->NotImplemented();
          return;
        }
        std::wstring title = L"Parley";
        std::wstring body;
        ClearPendingNotificationAction();
        bool has_key = false;
        if (const auto* args =
                std::get_if<flutter::EncodableMap>(call.arguments())) {
          const std::wstring sent_title = ArgumentString(*args, "title");
          if (!sent_title.empty()) {
            title = sent_title;
          }
          body = ArgumentString(*args, "body");
          if (offer) {
            pending_notification_action_ = "includeShareAudio";
            pending_notification_key_ = ArgumentUtf8(*args, "key");
            pending_notification_app_ = ArgumentUtf8(*args, "app");
            has_key = !pending_notification_key_.empty();
          }
        }
        if (offer && !has_key) {
          ClearPendingNotificationAction();
          result->Success(flutter::EncodableValue(false));
          return;
        }
        const bool shown = ShowNotification(title, body);
        if (!shown) {
          ClearPendingNotificationAction();
        }
        result->Success(flutter::EncodableValue(shown));
      });

  flutter_controller_->engine()->SetNextFrameCallback([&]() {
    this->Show();
  });

  // Flutter can complete the first frame before the "show window" callback is
  // registered. The following call ensures a frame is pending to ensure the
  // window is shown. It is a no-op if the first frame hasn't completed yet.
  flutter_controller_->ForceRedraw();

  return true;
}

void FlutterWindow::OnDestroy() {
  notifications_channel_.reset();
  if (tray_icon_added_) {
    Shell_NotifyIconW(NIM_DELETE, &tray_icon_);
    tray_icon_added_ = false;
  }
  // The channel holds a pointer into the engine's messenger: drop it
  // before the controller that owns the engine.
  window_channel_.reset();
  if (flutter_controller_) {
    flutter_controller_ = nullptr;
  }

  Win32Window::OnDestroy();
}

LRESULT
FlutterWindow::MessageHandler(HWND hwnd, UINT const message,
                              WPARAM const wparam,
                              LPARAM const lparam) noexcept {
  // Give Flutter, including plugins, an opportunity to handle window messages.
  if (flutter_controller_) {
    std::optional<LRESULT> result =
        flutter_controller_->HandleTopLevelWindowProc(hwnd, message, wparam,
                                                      lparam);
    if (result) {
      return *result;
    }
  }

  if (message == kTrayCallbackMessage) {
    const UINT event = LOWORD(lparam);
    if (event == WM_LBUTTONUP) {
      if (IsIconic(hwnd)) {
        ShowWindow(hwnd, SW_RESTORE);
      }
      SetForegroundWindow(hwnd);
    } else if (event == NIN_BALLOONUSERCLICK) {
      if (IsIconic(hwnd)) {
        ShowWindow(hwnd, SW_RESTORE);
      }
      SetForegroundWindow(hwnd);
      InvokeNotificationAction();
    } else if (event == NIN_BALLOONTIMEOUT) {
      // The banner timed out; a later click cannot belong to it.
      ClearPendingNotificationAction();
    }
    return 0;
  }

  switch (message) {
    case WM_FONTCHANGE:
      flutter_controller_->engine()->ReloadSystemFonts();
      break;
  }

  return Win32Window::MessageHandler(hwnd, message, wparam, lparam);
}

void FlutterWindow::SetFullscreen(bool on) {
  HWND hwnd = GetHandle();
  if (!hwnd || on == fullscreen_) {
    return;
  }
  if (on) {
    saved_placement_.length = sizeof(saved_placement_);
    if (!GetWindowPlacement(hwnd, &saved_placement_)) {
      return;
    }
    saved_style_ = GetWindowLongPtr(hwnd, GWL_STYLE);
    if (!GetWindowRect(hwnd, &saved_rect_)) {
      return;
    }
    MONITORINFO monitor = {};
    monitor.cbSize = sizeof(monitor);
    if (!GetMonitorInfo(MonitorFromWindow(hwnd, MONITOR_DEFAULTTOPRIMARY),
                        &monitor)) {
      return;
    }
    // Drop the frame and cover the monitor's FULL bounds (a maximized
    // window stops at the work area, leaving the taskbar visible).
    SetWindowLongPtr(hwnd, GWL_STYLE, saved_style_ & ~WS_OVERLAPPEDWINDOW);
    SetWindowPos(hwnd, HWND_TOP, monitor.rcMonitor.left,
                 monitor.rcMonitor.top,
                 monitor.rcMonitor.right - monitor.rcMonitor.left,
                 monitor.rcMonitor.bottom - monitor.rcMonitor.top,
                 SWP_NOOWNERZORDER | SWP_FRAMECHANGED);
    fullscreen_ = true;
  } else {
    SetWindowLongPtr(hwnd, GWL_STYLE, saved_style_);
    SetWindowPos(hwnd, nullptr, saved_rect_.left, saved_rect_.top,
                 saved_rect_.right - saved_rect_.left,
                 saved_rect_.bottom - saved_rect_.top,
                 SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_FRAMECHANGED);
    // Placement last: it restores the original show state (maximized
    // stays maximized), which a bare SetWindowPos would lose.
    SetWindowPlacement(hwnd, &saved_placement_);
    fullscreen_ = false;
  }
}

bool FlutterWindow::ShowNotification(const std::wstring& title,
                                     const std::wstring& body) {
  HWND hwnd = GetHandle();
  if (!hwnd) {
    return false;
  }
  // A balloon needs a notification-area icon. Add it on first use (the
  // feature is opt-in) and keep it while the app runs; its only jobs are
  // to carry the banner and, on a click, bring the window back.
  if (!tray_icon_added_) {
    tray_icon_ = {};
    tray_icon_.cbSize = sizeof(NOTIFYICONDATAW);
    tray_icon_.hWnd = hwnd;
    tray_icon_.uID = 1;
    tray_icon_.uFlags = NIF_ICON | NIF_TIP | NIF_MESSAGE;
    tray_icon_.uCallbackMessage = kTrayCallbackMessage;
    tray_icon_.hIcon =
        LoadIconW(GetModuleHandleW(nullptr), MAKEINTRESOURCEW(IDI_APP_ICON));
    wcsncpy_s(tray_icon_.szTip, L"Parley notifications", _TRUNCATE);
    if (!Shell_NotifyIconW(NIM_ADD, &tray_icon_)) {
      return false;
    }
    tray_icon_added_ = true;
  }
  // The app already played the poke cue, so the banner is silent. On
  // Windows 10 it also lands in the notification centre; Windows 11 shows
  // the balloon as a transient banner, which is the best an unpackaged
  // Win32 app can do without an MSIX identity.
  NOTIFYICONDATAW data = tray_icon_;
  data.uFlags = NIF_INFO;
  data.dwInfoFlags = NIIF_INFO | NIIF_NOSOUND;
  wcsncpy_s(data.szInfoTitle, title.c_str(), _TRUNCATE);
  wcsncpy_s(data.szInfo, body.c_str(), _TRUNCATE);
  return Shell_NotifyIconW(NIM_MODIFY, &data) != FALSE;
}

void FlutterWindow::ClearPendingNotificationAction() {
  pending_notification_action_.clear();
  pending_notification_key_.clear();
  pending_notification_app_.clear();
}

void FlutterWindow::InvokeNotificationAction() {
  if (pending_notification_action_.empty() || notifications_channel_ == nullptr) {
    ClearPendingNotificationAction();
    return;
  }
  flutter::EncodableMap args;
  args[flutter::EncodableValue("action")] =
      flutter::EncodableValue(pending_notification_action_);
  args[flutter::EncodableValue("key")] =
      flutter::EncodableValue(pending_notification_key_);
  args[flutter::EncodableValue("app")] =
      flutter::EncodableValue(pending_notification_app_);
  notifications_channel_->InvokeMethod(
      "action", std::make_unique<flutter::EncodableValue>(args));
  ClearPendingNotificationAction();
}
