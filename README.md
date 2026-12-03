# Remote Input

让小米蓝牙遥控器 2 Pro（2717:32B8）在 Linux 上提供两种输入：按住语音键说话，松开后通过阿里云一句话识别将文字输入当前应用；其他按键通过 Linux HID 工作，可自定义映射。

## 安装与配置

先用系统蓝牙设置配对遥控器。语音输入需要 BlueZ、Fcitx 5 和当前用户可执行的 `fcitx5-commit`。从源码打包需要 Rust、jq 和 dpkg-dev。

```sh
scripts/build-deb.sh
sudo apt install ./target/debian/remote-input_*.deb
install -d -m 700 ~/.config/remote-input
install -m 600 /usr/share/doc/remote-input/config.toml ~/.config/remote-input/config.toml
```

最后一条命令用于首次配置。打开 `~/.config/remote-input/config.toml`，填写阿里云上海地域智能语音交互项目的 AppKey，以及有权申请语音服务令牌的 AccessKey。配置文件包含明文凭据，请保持权限为 `600`。

```toml
[aliyun]
app_key = "你的项目 AppKey"
access_key_id = "你的 AccessKey ID"
access_key_secret = "你的 AccessKey Secret"

[buttons]
menu = "KEY_HOME"
```

## 语音输入

安装后重新连接遥控器。在桌面会话中执行 `remote-input` 即可前台运行。需要登录时自动启动，可改用用户服务：

```sh
systemctl --user enable --now remote-input.service
```

将光标放在输入框，按住语音键说话，然后松开。每段录音最长 60 秒，保存在内存中，识别时会上传至阿里云，可能产生费用。修改凭据后重启程序或执行 `systemctl --user restart remote-input`。服务错误可用 `journalctl --user -u remote-input` 查看。

## HID 按键

在 `[buttons]` 中填写要修改的按键。可用名称为 `power`、`confirm`、`up`、`down`、`left`、`right`、`back`、`volume_up`、`volume_down`、`menu` 和 `live`。值可为 Linux 键名（如 `KEY_SPACE`）、`disabled` 或 `original`。电源键默认禁用，语音键保留给录音。

```sh
sudo remote-input apply-buttons "$HOME/.config/remote-input/config.toml"
```

重新连接遥控器后生效。映射由系统 udev hwdb 应用，对这台电脑上同型号的遥控器有效。清空 `[buttons]` 后再次执行并重连，即可恢复软件包默认值。

## 卸载

```sh
systemctl --user disable --now remote-input.service
sudo apt remove remote-input
```

重新连接遥控器后恢复系统原有的按键行为。
