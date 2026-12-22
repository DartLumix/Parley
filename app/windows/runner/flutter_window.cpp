#include "flutter_window.h"

#include <flutter/standard_method_codec.h>

#include <cstdint>
#include <cstdlib>
#include <optional>
#include <string>
#include <utility>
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


#ifndef MOD_NOREPEAT
#define MOD_NOREPEAT 0x4000
#endif

const flutter::EncodableValue* FindKey(const flutter::EncodableMap& map,
                                       const char* key) {
  const auto it = map.find(flutter::EncodableValue(key));
  return it == map.end() ? nullptr : &it->second;
}

bool MapBool(const flutter::EncodableMap& map, const char* key,
             bool fallback = false) {
  const auto* value = FindKey(map, key);
  if (value == nullptr) return fallback;
  const auto* flag = std::get_if<bool>(value);
  return flag == nullptr ? fallback : *flag;
}

std::string MapUtf8(const flutter::EncodableMap& map, const char* key,
                    const char* fallback = "") {
  const auto* value = FindKey(map, key);
  if (value == nullptr) return std::string(fallback);
  const auto* text = std::get_if<std::string>(value);
  return text == nullptr ? std::string(fallback) : *text;
}

const flutter::EncodableList* MapList(const flutter::EncodableMap& map,
                                      const char* key) {
  const auto* value = FindKey(map, key);
  if (value == nullptr) return nullptr;
  return std::get_if<flutter::EncodableList>(value);
}

int64_t MapInt(const flutter::EncodableMap& map, const char* key,
               int64_t fallback = 0) {
  const auto* value = FindKey(map, key);
  if (value == nullptr) return fallback;
  // Not `small`/`large`: the Windows SDK (rpcndr.h, via windows.h) defines
  // both as macros, so those names become `char` after preprocessing.
  if (const auto* as_i32 = std::get_if<int32_t>(value)) return *as_i32;
  if (const auto* as_i64 = std::get_if<int64_t>(value)) return *as_i64;
  return fallback;
}

// Parse one canonical combo (`ctrl+alt+m`) into Win32 modifier flags and
// a virtual-key code. Mirrors the Dart validator and the Linux trigger
// translation: letters, digits, F1-F12 and navigation keys.
bool ParseShortcut(const std::string& combo, UINT* mods, UINT* vk) {
  UINT modifier_flags = 0;
  std::string key;
  size_t start = 0;
  while (start <= combo.size()) {
    const size_t plus = combo.find('+', start);
    const std::string part = combo.substr(
        start, plus == std::string::npos ? std::string::npos : plus - start);
    if (!part.empty()) {
      if (part == "ctrl") {
        modifier_flags |= MOD_CONTROL;
      } else if (part == "alt") {
        modifier_flags |= MOD_ALT;
      } else if (part == "shift") {
        modifier_flags |= MOD_SHIFT;
      } else if (part == "super") {
        modifier_flags |= MOD_WIN;
      } else if (key.empty()) {
        key = part;
      } else {
        return false;
      }
    }
    if (plus == std::string::npos) break;
    start = plus + 1;
  }
  if (modifier_flags == 0 || key.empty()) return false;
  UINT virtual_key = 0;
  if (key.size() == 1) {
    const unsigned char ch = static_cast<unsigned char>(key[0]);
    if (ch >= 'a' && ch <= 'z') {
      virtual_key = static_cast<UINT>(ch - 'a' + 'A');
    } else if (ch >= '0' && ch <= '9') {
      virtual_key = static_cast<UINT>(ch);
    } else {
      return false;
    }
  } else if (key.size() >= 2 && key[0] == 'f' &&
             key.find_first_not_of("0123456789", 1) == std::string::npos) {
    const int n = std::atoi(key.c_str() + 1);
    if (n < 1 || n > 12) return false;
    virtual_key = VK_F1 + static_cast<UINT>(n - 1);
  } else if (key == "space") {
    virtual_key = VK_SPACE;
  } else if (key == "enter") {
    virtual_key = VK_RETURN;
  } else if (key == "tab") {
    virtual_key = VK_TAB;
  } else if (key == "escape") {
    virtual_key = VK_ESCAPE;
  } else if (key == "backspace") {
    virtual_key = VK_BACK;
  } else if (key == "delete") {
    virtual_key = VK_DELETE;
  } else if (key == "insert") {
    virtual_key = VK_INSERT;
  } else if (key == "home") {
    virtual_key = VK_HOME;
  } else if (key == "end") {
    virtual_key = VK_END;
  } else if (key == "pageup") {
    virtual_key = VK_PRIOR;
  } else if (key == "pagedown") {
    virtual_key = VK_NEXT;
  } else if (key == "up") {
    virtual_key = VK_UP;
  } else if (key == "down") {
    virtual_key = VK_DOWN;
  } else if (key == "left") {
    virtual_key = VK_LEFT;
  } else if (key == "right") {
    virtual_key = VK_RIGHT;
  } else if (key == "printscreen") {
    virtual_key = VK_SNAPSHOT;
  } else if (key == "pause") {
    virtual_key = VK_PAUSE;
  } else {
    return false;
  }
  *mods = modifier_flags;
  *vk = virtual_key;
  return true;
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

  tray_channel_ =
      std::make_unique<flutter::MethodChannel<flutter::EncodableValue>>(
          flutter_controller_->engine()->messenger(), "parley/tray",
          &flutter::StandardMethodCodec::GetInstance());
  tray_channel_->SetMethodCallHandler(
      [this](const flutter::MethodCall<flutter::EncodableValue>& call,
             std::unique_ptr<flutter::MethodResult<flutter::EncodableValue>>
                 result) {
        if (call.method_name() != "update") {
          result->NotImplemented();
          return;
        }
        const auto* args =
            std::get_if<flutter::EncodableMap>(call.arguments());
        if (args == nullptr) {
          result->Success(flutter::EncodableValue(false));
          return;
        }
        tray_state_ = *args;
        tray_enabled_ = MapBool(tray_state_, "enabled");
        if (tray_enabled_) {
          if (EnsureTrayIcon()) {
            UpdateTrayTooltip(MapUtf8(tray_state_, "status"));
          }
        } else if (tray_icon_added_) {
          if (!notifications_used_) {
            Shell_NotifyIconW(NIM_DELETE, &tray_icon_);
            tray_icon_added_ = false;
          } else {
            UpdateTrayTooltip("");
          }
        }
        result->Success(flutter::EncodableValue(true));
      });

  shortcuts_channel_ =
      std::make_unique<flutter::MethodChannel<flutter::EncodableValue>>(
          flutter_controller_->engine()->messenger(), "parley/shortcuts",
          &flutter::StandardMethodCodec::GetInstance());
  shortcuts_channel_->SetMethodCallHandler(
      [this](const flutter::MethodCall<flutter::EncodableValue>& call,
             std::unique_ptr<flutter::MethodResult<flutter::EncodableValue>>
                 result) {
        if (call.method_name() != "set") {
          result->NotImplemented();
          return;
        }
        const auto* args =
            std::get_if<flutter::EncodableMap>(call.arguments());
        if (args != nullptr) {
          RegisterShortcuts(*args);
        }
        result->Success(flutter::EncodableValue(true));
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
  UnregisterShortcuts();
  shortcuts_channel_.reset();
  tray_channel_.reset();
  tray_state_.clear();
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
      if (tray_enabled_) {
        ShowTrayMenu();
      } else {
        if (IsIconic(hwnd)) {
          ShowWindow(hwnd, SW_RESTORE);
        }
        SetForegroundWindow(hwnd);
      }
    } else if (event == WM_RBUTTONUP || event == WM_CONTEXTMENU) {
      if (tray_enabled_) {
        ShowTrayMenu();
      }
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

  if (message == WM_HOTKEY) {
    const UINT id = static_cast<UINT>(wparam);
    const auto it = hotkey_actions_.find(id);
    if (it != hotkey_actions_.end() && shortcuts_channel_ != nullptr) {
      shortcuts_channel_->InvokeMethod(
          "trigger",
          std::make_unique<flutter::EncodableValue>(it->second));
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
  // A balloon needs a notification-area icon. Add it on first use and
  // keep it while the app runs; the same icon carries the opt-in tray
  // dashboard menu when that setting is on.
  notifications_used_ = true;
  if (!EnsureTrayIcon()) {
    return false;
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


bool FlutterWindow::EnsureTrayIcon() {
  if (tray_icon_added_) return true;
  HWND hwnd = GetHandle();
  if (!hwnd) return false;
  tray_icon_ = {};
  tray_icon_.cbSize = sizeof(NOTIFYICONDATAW);
  tray_icon_.hWnd = hwnd;
  tray_icon_.uID = 1;
  tray_icon_.uFlags = NIF_ICON | NIF_TIP | NIF_MESSAGE;
  tray_icon_.uCallbackMessage = kTrayCallbackMessage;
  tray_icon_.hIcon =
      LoadIconW(GetModuleHandleW(nullptr), MAKEINTRESOURCEW(IDI_APP_ICON));
  wcsncpy_s(tray_icon_.szTip, L"Parley", _TRUNCATE);
  if (!Shell_NotifyIconW(NIM_ADD, &tray_icon_)) {
    return false;
  }
  tray_icon_added_ = true;
  return true;
}

void FlutterWindow::UpdateTrayTooltip(const std::string& status) {
  if (!tray_icon_added_) return;
  std::wstring tip = L"Parley";
  const std::wstring wide_status = WideFromUtf8(status);
  if (!wide_status.empty()) {
    tip += L" \u2014 ";
    tip += wide_status;
  }
  wcsncpy_s(tray_icon_.szTip, tip.c_str(), _TRUNCATE);
  NOTIFYICONDATAW data = tray_icon_;
  data.uFlags = NIF_TIP;
  Shell_NotifyIconW(NIM_MODIFY, &data);
}

void FlutterWindow::InvokeTrayAction(const std::string& action,
                                     const std::string& id) {
  HWND hwnd = GetHandle();
  if (action == "open") {
    if (hwnd) {
      if (IsIconic(hwnd)) ShowWindow(hwnd, SW_RESTORE);
      SetForegroundWindow(hwnd);
    }
    return;
  }
  if (hwnd && (action == "shareScreen" || action == "manageStream")) {
    // These open a dialog in the main window: bring it forward first.
    // Share camera starts directly and leaves the window alone.
    if (IsIconic(hwnd)) ShowWindow(hwnd, SW_RESTORE);
    SetForegroundWindow(hwnd);
  }
  if (tray_channel_ == nullptr) return;
  flutter::EncodableMap args;
  args[flutter::EncodableValue("action")] = flutter::EncodableValue(action);
  if (!id.empty()) {
    args[flutter::EncodableValue("id")] = flutter::EncodableValue(id);
  }
  tray_channel_->InvokeMethod(
      "action", std::make_unique<flutter::EncodableValue>(args));
}

void FlutterWindow::ShowTrayMenu() {
  if (!tray_enabled_) return;
  HWND hwnd = GetHandle();
  if (!hwnd) return;
  const bool connected = MapBool(tray_state_, "connected");
  const bool in_channel = MapBool(tray_state_, "inChannel");
  const bool in_voice = connected && in_channel;
  const bool deafened = MapBool(tray_state_, "deafened");
  const bool mic_muted = MapBool(tray_state_, "micMuted");
  const bool afk = MapBool(tray_state_, "afk");
  const bool sharing = MapBool(tray_state_, "sharing");
  const bool can_screen = MapBool(tray_state_, "canShareScreen");
  const bool can_camera = MapBool(tray_state_, "canShareCamera");
  const std::string status = MapUtf8(tray_state_, "status", "Parley");

  HMENU menu = CreatePopupMenu();
  if (menu == nullptr) return;
  std::map<UINT, std::pair<std::string, std::string>> commands;
  UINT next_id = 1000;

  auto add_item = [&](HMENU target, const std::wstring& label,
                      const std::string& action, const std::string& id,
                      bool enabled, bool checked) {
    UINT command = 0;
    if (!action.empty()) {
      command = next_id++;
      commands[command] = {action, id};
    }
    UINT flags = MF_STRING;
    if (!enabled) flags |= MF_GRAYED;
    if (checked) flags |= MF_CHECKED;
    AppendMenuW(target, flags, command, label.c_str());
  };
  auto add_separator = [&](HMENU target) {
    AppendMenuW(target, MF_SEPARATOR, 0, nullptr);
  };

  // Header line.
  add_item(menu, WideFromUtf8(status), "", "", false, false);
  add_separator(menu);

  HMENU audio = CreatePopupMenu();
  add_item(audio, L"Mute microphone", "toggleMute", "",
           in_voice && !deafened && !afk, mic_muted);
  add_item(audio, L"Deafen (mic and sound)", "toggleDeafen", "", in_voice,
           deafened);
  add_item(audio, L"AFK (away)", "toggleAfk", "", in_voice && !deafened, afk);
  AppendMenuW(menu, MF_POPUP, reinterpret_cast<UINT_PTR>(audio), L"Audio");

  HMENU sharing_menu = CreatePopupMenu();
  add_item(sharing_menu, L"Share screen...", "shareScreen", "",
           in_voice && can_screen && !sharing, false);
  add_item(sharing_menu, L"Share camera", "shareCamera", "",
           in_voice && can_camera && !sharing, false);
  add_separator(sharing_menu);
  add_item(sharing_menu, L"Manage stream...", "manageStream", "", sharing,
           false);
  add_item(sharing_menu, L"Stop sharing", "stopShare", "", sharing, false);
  AppendMenuW(menu, MF_POPUP, reinterpret_cast<UINT_PTR>(sharing_menu),
              L"Sharing");

  const flutter::EncodableList* channels = MapList(tray_state_, "channels");
  std::string current_channel_id;
  if (channels != nullptr) {
    for (const auto& value : *channels) {
      const auto* channel = std::get_if<flutter::EncodableMap>(&value);
      if (channel != nullptr && MapBool(*channel, "current")) {
        current_channel_id = MapUtf8(*channel, "id");
      }
    }
  }

  HMENU channels_menu = CreatePopupMenu();
  if (channels == nullptr || channels->empty()) {
    add_item(channels_menu, connected ? L"No channels" : L"Not connected", "",
             "", false, false);
  } else {
    for (const auto& value : *channels) {
      const auto* channel = std::get_if<flutter::EncodableMap>(&value);
      if (channel == nullptr) continue;
      const bool current = MapBool(*channel, "current");
      add_item(channels_menu, WideFromUtf8(MapUtf8(*channel, "name", "channel")),
               "joinChannel", MapUtf8(*channel, "id"), connected && !current,
               current);
    }
  }
  if (in_channel) {
    add_separator(channels_menu);
    add_item(channels_menu, L"Leave channel", "leaveChannel", "", connected,
             false);
  }
  AppendMenuW(menu, MF_POPUP, reinterpret_cast<UINT_PTR>(channels_menu),
              L"Channels");

  HMENU online_menu = CreatePopupMenu();
  const flutter::EncodableList* online = MapList(tray_state_, "online");
  if (online == nullptr || online->empty()) {
    add_item(online_menu, connected ? L"Nobody online" : L"Not connected", "",
             "", false, false);
  } else {
    for (const auto& value : *online) {
      const auto* user = std::get_if<flutter::EncodableMap>(&value);
      if (user == nullptr) continue;
      const std::string name = MapUtf8(*user, "name", "user");
      const bool self = MapBool(*user, "self");
      const bool muted = MapBool(*user, "muted");
      const std::string channel_name = MapUtf8(*user, "channelName");
      const std::string user_status = MapUtf8(*user, "status");
      const std::string user_channel_id = MapUtf8(*user, "channelId");
      std::wstring label = WideFromUtf8(name);
      if (self) label += L" (you)";
      label += L" \u2014 ";
      label += WideFromUtf8(channel_name.empty() ? "Online" : channel_name);
      if (muted) label += L", muted";
      if (!user_status.empty()) label += L", away";

      HMENU user_menu = CreatePopupMenu();
      if (!channel_name.empty()) {
        add_item(user_menu, L"In " + WideFromUtf8(channel_name), "", "", false,
                 false);
      } else {
        add_item(user_menu, L"Not in a voice channel", "", "", false, false);
      }
      if (muted) {
        add_item(user_menu, L"Microphone muted", "", "", false, false);
      }
      if (!user_status.empty()) {
        add_item(user_menu, L"Away: " + WideFromUtf8(user_status), "", "",
                 false, false);
      }
      add_separator(user_menu);
      add_item(user_menu, L"Poke " + WideFromUtf8(name), "poke",
               std::to_string(MapInt(*user, "id")), connected && !self, false);
      if (!self && !user_channel_id.empty() &&
          user_channel_id != current_channel_id) {
        add_item(user_menu,
                 L"Join " +
                     WideFromUtf8(channel_name.empty() ? "channel"
                                                       : channel_name),
                 "joinChannel", user_channel_id, connected, false);
      }
      AppendMenuW(online_menu, MF_POPUP,
                  reinterpret_cast<UINT_PTR>(user_menu), label.c_str());
    }
  }
  AppendMenuW(menu, MF_POPUP, reinterpret_cast<UINT_PTR>(online_menu),
              L"Online");

  add_separator(menu);
  add_item(menu, L"Open Parley", "open", "", true, false);

  POINT cursor{};
  GetCursorPos(&cursor);
  SetForegroundWindow(hwnd);
  const UINT command = static_cast<UINT>(TrackPopupMenu(
      menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, cursor.x, cursor.y, 0, hwnd,
      nullptr));
  PostMessageW(hwnd, WM_NULL, 0, 0);
  DestroyMenu(menu);
  if (command != 0) {
    const auto it = commands.find(command);
    if (it != commands.end()) {
      InvokeTrayAction(it->second.first, it->second.second);
    }
  }
}

void FlutterWindow::UnregisterShortcuts() {
  HWND hwnd = GetHandle();
  for (const auto& entry : hotkey_actions_) {
    if (hwnd) RegisterHotKey(hwnd, entry.first, 0, 0);
  }
  hotkey_actions_.clear();
}

void FlutterWindow::RegisterShortcuts(
    const flutter::EncodableMap& bindings) {
  UnregisterShortcuts();
  HWND hwnd = GetHandle();
  if (!hwnd) return;
  UINT id = 1;
  for (const auto& entry : bindings) {
    const auto* action = std::get_if<std::string>(&entry.first);
    const auto* trigger = std::get_if<std::string>(&entry.second);
    if (action == nullptr || trigger == nullptr || trigger->empty()) continue;
    UINT mods = 0;
    UINT vk = 0;
    if (!ParseShortcut(*trigger, &mods, &vk)) continue;
    if (RegisterHotKey(hwnd, id, mods | MOD_NOREPEAT, vk)) {
      hotkey_actions_[id] = *action;
      ++id;
    }
  }
}
