# Remote Input

**ATVV Remote**:
A paired Bluetooth HID device that exposes the ATVV GATT service and supplies encoded voice audio.
_Avoid_: Microphone, generic remote

**ATVV Profile**:
The negotiated ATVV protocol and codec variant that defines control messages, audio framing, sample rate, and decoder state rules.
_Avoid_: Device model, fixed ATVV format

**Capture**:
A bounded voice utterance beginning with an ATVV `AUDIO_START` control event and ending with `AUDIO_STOP` or a safety stop.
_Avoid_: Recording session, stream

**Text Commit**:
Insertion of the Aliyun transcript into the focused application through Fcitx 5.

**Physical Button**:
A non-voice control exposed by the certified ATVV Remote through its Bluetooth HID input device, including power, confirm, direction, back, volume, menu, and live controls.
_Avoid_: Voice button, logical action

**Logical Key**:
A standard Linux input key code emitted for a Physical Button and interpreted by the desktop or focused application.
_Avoid_: Command, application action


**Button Mapping**:
A system-wide Linux hwdb association between a physical HID scan code and a logical key.
