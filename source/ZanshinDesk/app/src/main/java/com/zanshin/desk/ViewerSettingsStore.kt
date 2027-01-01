package com.zanshin.desk

import android.content.Context

/** Persists viewer-side stream/player preferences on the device. */
class ViewerSettingsStore(context: Context) {
    private val prefs = context.applicationContext
        .getSharedPreferences("zanshin_viewer_settings", Context.MODE_PRIVATE)

    fun load(): ViewerSettings {
        val defaults = ViewerSettings()
        val defaultStream = defaults.stream
        val stream = StreamSettings(
            fps = prefs.getInt("fps", defaultStream.fps),
            quality = enumOrDefault(
                prefs.getString("quality", null),
                defaultStream.quality
            ),
            resolution = enumOrDefault(
                prefs.getString("resolution", null),
                defaultStream.resolution
            ),
            customWidth = prefs.getInt("custom_width", defaultStream.customWidth),
            customHeight = prefs.getInt("custom_height", defaultStream.customHeight),
            autoBitrate = prefs.getBoolean("auto_bitrate", defaultStream.autoBitrate),
            manualBitrateMbps = prefs.getInt("manual_bitrate_mbps", defaultStream.manualBitrateMbps)
        )
        // v1 stored the mode while it was still being tuned; start those installs
        // from Fit so a leftover Fill/Stretch selection cannot distort the stream.
        val displayMode = if (prefs.getInt("display_mode_schema", 1) >= 2) {
            enumOrDefault(prefs.getString("display_mode", null), defaults.displayMode)
        } else {
            defaults.displayMode
        }
        return ViewerSettings(
            stream = stream,
            orientation = enumOrDefault(
                prefs.getString("orientation", null),
                defaults.orientation
            ),
            touchMode = enumOrDefault(
                prefs.getString("touch_mode", null),
                defaults.touchMode
            ),
            displayMode = displayMode,
            fullscreen = prefs.getBoolean("fullscreen", defaults.fullscreen),
            statsVisible = prefs.getBoolean("stats_visible", defaults.statsVisible)
        ).normalized()
    }

    fun save(settings: ViewerSettings) {
        prefs.edit()
            .putInt("fps", settings.stream.fps)
            .putString("quality", settings.stream.quality.name)
            .putString("resolution", settings.stream.resolution.name)
            .putInt("custom_width", settings.stream.customWidth)
            .putInt("custom_height", settings.stream.customHeight)
            .putBoolean("auto_bitrate", settings.stream.autoBitrate)
            .putInt("manual_bitrate_mbps", settings.stream.manualBitrateMbps)
            .putString("orientation", settings.orientation.name)
            .putString("touch_mode", settings.touchMode.name)
            .putString("display_mode", settings.displayMode.name)
            .putInt("display_mode_schema", 2)
            .putBoolean("fullscreen", settings.fullscreen)
            .putBoolean("stats_visible", settings.statsVisible)
            .apply()
    }

    private inline fun <reified T : Enum<T>> enumOrDefault(name: String?, default: T): T =
        if (name == null) default else enumValues<T>().firstOrNull { it.name == name } ?: default
}
