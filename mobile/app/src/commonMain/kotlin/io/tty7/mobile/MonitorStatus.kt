package io.tty7.mobile

internal fun monitorConnectionText(
    state: RemoteState, networkName: String?, blocked: Boolean = false, idleRestricted: Boolean = false,
): String {
    if (networkName == null) return "网络不可用，等待恢复"
    if (idleRestricted) return "系统休眠限制联网，请允许后台联网"
    if (blocked) return "系统已限制网络访问，等待恢复"
    val status = when {
        state.connected && state.agentMonitoring -> "已连接电脑，通知接收正常"
        state.connected -> "已连接电脑，正在订阅 Agent 通知"
        state.reconnecting && state.status == "Disconnected" -> "正在重新连接"
        else -> connectionStatus(state.status)
    }
    return "$networkName · $status"
}
