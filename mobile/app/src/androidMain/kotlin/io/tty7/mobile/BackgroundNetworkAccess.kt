package io.tty7.mobile

import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.PowerManager
import android.provider.Settings

/** The encrypted relay needs network access during Doze as well as a running service. */
internal object BackgroundNetworkAccess {
    const val REQUEST_ACTION = "io.tty7.mobile.ALLOW_BACKGROUND_NETWORK"

    fun allowed(context: Context): Boolean = context.getSystemService(PowerManager::class.java)
        .isIgnoringBatteryOptimizations(context.packageName)

    fun requestIntent(context: Context): Intent = Intent(Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS,
        Uri.parse("package:${context.packageName}"))
}
