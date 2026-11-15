# Android 输入法切换英文后首字母重复

状态：已修复并安装最终版本；同机复测及 9 项自动测试通过，用户确认恢复正常。

## 环境

- 核查日期：2026-11-15。
- 设备：HONOR PTP-AN00，Android 16 / API 36，当前 ADB 连接设备。
- 应用：`io.tty7.mobile`，版本 1.0.2，versionCode 3。
- 输入法：豆包输入法 1.5.3，键盘内通过中/英按钮临时切换英文。
- 输入位置：原生终端中的 Agent 消息编辑区。系统确认输入连接为
  `NativeTerminalView$TerminalInputConnection`。
- 用户反馈：稳定复现。

## 复现与实测

1. 在 Agent 消息编辑区输入中文“你好”。
2. 在豆包键盘内切换英文，输入 `hello`。
3. 确认候选词前，现场截图显示终端已有“你好h”，键盘候选栏仍为 `hello`。
4. 通过 ADB 点击候选词 `hello`，实测终端变为“你好hhello”。

预期文字为“你好hello”；实际多出一个 `h`。重复在消息编辑阶段即可见，
不需要发送消息。步骤 1–2 由用户操作并报告，步骤 3–4 已截图核验。

## 根因与修复

- 原生输入入口为
  `mobile/app/src/androidMain/kotlin/io/tty7/mobile/NativeTerminalView.kt`
  的 `TerminalInputConnection`。
- 自定义输入连接此前继承 `BaseInputConnection.getExtractedText()` 的空结果，
  未向输入法提供编辑文本快照。
- 临时事件日志确认：豆包在切换英文时读取该快照失败，首字母依次收到
  `setComposingText("h") → finishComposingText() → setComposingText("h")`。
  前一个 `h` 因结束合成被发送，后续 `hello` 又作为新候选提交，导致重复。
- 提供同一个本地输入缓冲区的完整快照，包含文本、选区和请求的样式；
  快照使用独立副本，旧连接查询返回空值。快照不是远端终端屏幕的提取结果。
- 支持输入法请求的快照监控，在批量编辑结束后先更新快照、再通知选区。
  同时修正嵌套 `endBatchEdit()` 的返回值。
- 仅修改批量通知时机未消除重复；补齐快照后，同机复测的首字母由
  `setComposingRegion(2, 3)` 保持在原候选区，最终仅发送一次 `hello`。
- 临时诊断日志已从最终实现移除。

## 验证记录

- 原设备、原豆包输入法，用户重新操作“你好 → 切英文 → hello → 确认候选”。
  截图确认终端结果为“你好hello”，事件日志确认没有提前发送独立 `h`。
- 本次真机修复复测使用普通 shell 编辑区；最初的复现现场为 Agent 编辑区。
  两者均由同一个 `NativeTerminalView` 输入适配处理。
- 最终无诊断日志的版本中，用户完成连续中英文切换回测并反馈“看起来已经修好了”。
  最终截图文字为“你好hello 测试test 测试hello”，无重复首字母。
- 新增自动测试覆盖快照文本、选区、合成文本与样式、副本隔离、旧连接保护，
  以及嵌套批量编辑的提交次数与返回值。
- 最终 release 构建和 lintVital 通过；在同一真机运行
  `NativeTerminalViewTest` 全部 9 项通过，包括中文预编辑、确认与删除一次、
  旧连接隔离、终端特殊按键，以及本次新增快照和批量编辑测试。
- release 测试使用临时 Gradle init 脚本指定 `testBuildType = "release"`，
  通过 `adb install -r` 保留原应用数据安装；测试完成后已移除测试 APK。

复现自动测试时，先将以下内容保存为 `/tmp/tty7-ime-release-tests.gradle`，
继续使用项目已有 release 签名配置：

```groovy
gradle.beforeProject { p ->
    p.plugins.withId("com.android.application") {
        p.android.testBuildType = "release"
    }
}
```

```sh
cd mobile
ANDROID_HOME="$HOME/Library/Android/sdk" ./gradlew -I /tmp/tty7-ime-release-tests.gradle \
  :app:assembleRelease :app:assembleReleaseAndroidTest
adb install -r app/build/outputs/apk/release/app-release.apk
adb install -r app/build/outputs/apk/androidTest/release/app-release-androidTest.apk
adb shell am instrument -w -r -e class io.tty7.mobile.NativeTerminalViewTest \
  io.tty7.mobile.test/androidx.test.runner.AndroidJUnitRunner
```

## 已确认的修复与验收范围

- 修复原生终端输入适配中的已确认问题。
- 在同一设备、同一输入法验证中英文切换后输入 `hello`，只出现一次完整单词。
- 回归中文候选、英文候选、退格和连续中英文切换。
- 本轮以当前设备和豆包输入法为验收环境。
