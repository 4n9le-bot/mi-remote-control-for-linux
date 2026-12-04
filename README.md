# Remote Input

让小米蓝牙遥控器 2 Pro（2717:32B8）在 Linux 上提供两种输入：按住语音键说话，松开后通过阿里云一句话识别将文字输入当前应用；其他按键通过 Linux HID 工作，可自定义映射。

## 构建与配置

使用 Rust 1.85 或更高版本，在项目根目录构建并运行可执行文件：

```sh
cargo build --release --locked
./target/release/remote-input
```

如果 `~/.config/remote-input/config.toml` 不存在，程序会创建它。凭据为空时，程序会提示配置文件的位置并退出。填写阿里云上海地域智能语音交互项目的 AppKey，以及有权申请语音服务令牌的 AccessKey。文件以明文保存凭据，请保留创建时的 `600` 权限。

```toml
[aliyun]
app_key = "你的项目 AppKey"
access_key_id = "你的 AccessKey ID"
access_key_secret = "你的 AccessKey Secret"

[buttons]
power = "disabled"
menu = "KEY_HOME"
```

## 语音输入

语音输入需要 BlueZ、Fcitx 5 和当前用户可执行的 `fcitx5-commit`。用系统蓝牙设置配对遥控器。首次使用时，安装默认按键规则并重新连接遥控器，让语音键专用于录音，并禁用电源键：

```sh
sudo install -Dm644 contrib/90-remote-input.hwdb /etc/udev/hwdb.d/90-remote-input.hwdb
sudo systemd-hwdb --strict update
```

在桌面会话中执行 `./target/release/remote-input` 即可前台运行。需要登录时自动启动，可改用 systemd 用户服务：

```sh
sudo install -Dm755 target/release/remote-input /usr/local/bin/remote-input
install -Dm644 contrib/remote-input.service ~/.config/systemd/user/remote-input.service
systemctl --user daemon-reload
systemctl --user enable --now remote-input.service
```

将光标放在输入框，按住语音键说话，然后松开。每段录音最长 60 秒，保存在内存中，识别时会上传至阿里云，可能产生费用。修改凭据后重启程序或执行 `systemctl --user restart remote-input`。服务错误可用 `journalctl --user -u remote-input` 查看。

## HID 按键

在 `[buttons]` 中填写要修改的按键。可用名称为 `power`、`confirm`、`up`、`down`、`left`、`right`、`back`、`volume_up`、`volume_down`、`menu` 和 `live`。值可为 Linux 键名（如 `KEY_SPACE`）、`disabled` 或 `original`。电源键默认禁用，语音键保留给录音。

```sh
sudo ./target/release/remote-input apply-buttons "$HOME/.config/remote-input/config.toml"
```

重新连接遥控器后生效。映射由系统 udev hwdb 应用，对这台电脑上同型号的遥控器有效。清空 `[buttons]` 后再次执行并重连，即可恢复默认按键规则。

## 卸载

如果安装了用户服务，先停用服务并移除手动安装的文件：

```sh
systemctl --user disable --now remote-input.service
rm -f ~/.config/systemd/user/remote-input.service
systemctl --user daemon-reload
sudo rm -f /usr/local/bin/remote-input
```

移除默认和自定义按键规则，然后重新连接遥控器，即可恢复系统原有的按键行为：

```sh
sudo rm -f /etc/udev/hwdb.d/90-remote-input.hwdb /etc/udev/hwdb.d/99-remote-input-button-mapping.hwdb
sudo systemd-hwdb --strict update
```
