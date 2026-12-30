package com.zanshin.desk

import java.io.File
import java.io.IOException
import java.security.MessageDigest
import java.util.concurrent.TimeUnit
import okhttp3.OkHttpClient
import okhttp3.Request

/**
 * Политика загрузки аватара. Аватары GitHub/Яндекса всегда доступны по HTTPS,
 * поэтому HTTP и прочие схемы отклоняются и заменяются аккуратным плейсхолдером.
 */
object AvatarPolicy {
    const val MAX_AVATAR_BYTES = 1_000_000
    private const val MAX_URL_LENGTH = 2048

    fun isSupportedUrl(url: String?): Boolean {
        val value = url?.trim().orEmpty()
        if (value.length < 12 || value.length > MAX_URL_LENGTH) return false
        if (!value.startsWith("https://")) return false
        if (value.any { it.isWhitespace() || it.code < 0x20 }) return false
        val hostAndPath = value.substring("https://".length)
        return hostAndPath.isNotBlank() && !hostAndPath.startsWith("/")
    }

    /** Имя файла в диске-кэше: SHA-256 от URL (безопасно и детерминированно). */
    fun cacheKey(url: String): String =
        sha256Hex(url.trim().toByteArray(Charsets.UTF_8))

    /** Проверяет сигнатуру изображения, чтобы не кэшировать HTML-страницы ошибок. */
    fun looksLikeImage(bytes: ByteArray): Boolean {
        if (bytes.size < 12) return false
        val png = bytes[0] == 0x89.toByte() && bytes[1] == 0x50.toByte() &&
            bytes[2] == 0x4E.toByte() && bytes[3] == 0x47.toByte()
        val jpeg = bytes[0] == 0xFF.toByte() && bytes[1] == 0xD8.toByte() && bytes[2] == 0xFF.toByte()
        val gif = bytes[0] == 'G'.code.toByte() && bytes[1] == 'I'.code.toByte() && bytes[2] == 'F'.code.toByte()
        val webp = bytes[0] == 'R'.code.toByte() && bytes[1] == 'I'.code.toByte() &&
            bytes[2] == 'F'.code.toByte() && bytes[3] == 'F'.code.toByte() &&
            bytes[8] == 'W'.code.toByte() && bytes[9] == 'E'.code.toByte() &&
            bytes[10] == 'B'.code.toByte() && bytes[11] == 'P'.code.toByte()
        return png || jpeg || gif || webp
    }

    private fun sha256Hex(input: ByteArray): String =
        MessageDigest.getInstance("SHA-256").digest(input)
            .joinToString("") { byte -> "%02x".format(byte.toInt() and 0xFF) }
}

/**
 * Загружает байты аватара по HTTPS и кэширует их на диск. Не использует
 * Android API, поэтому кэширование и сетевые ошибки проверяются JVM-тестами.
 */
class AvatarHttpCache(
    private val dir: File,
    private val client: OkHttpClient = sharedAvatarClient(),
    private val maxBytes: Int = AvatarPolicy.MAX_AVATAR_BYTES,
    private val urlValidator: (String?) -> Boolean = AvatarPolicy::isSupportedUrl
) {
    private fun fileFor(url: String): File = File(dir, AvatarPolicy.cacheKey(url))

    /** Возвращает байты из дискового кэша, если файл цел и не превышает лимит. */
    fun cached(url: String): ByteArray? {
        val file = fileFor(url)
        if (!file.isFile) return null
        return try {
            val bytes = file.readBytes()
            if (bytes.isEmpty() || bytes.size > maxBytes || !AvatarPolicy.looksLikeImage(bytes)) {
                file.delete()
                null
            } else {
                bytes
            }
        } catch (_: IOException) {
            null
        }
    }

    /** Удаляет испорченную запись кэша (например, не декодировавшуюся в Bitmap). */
    fun evict(url: String) {
        runCatching { fileFor(url).delete() }
    }

    /**
     * Возвращает байты аватара: из кэша или по сети. При любой проблеме
     * (неподдерживаемый URL, сеть, не-200, не картинка, слишком большой ответ)
     * возвращает null — вызывающий код покажет плейсхолдер.
     */
    fun fetch(url: String): ByteArray? {
        val clean = url.trim()
        if (!urlValidator(clean)) return null
        cached(clean)?.let { return it }

        val request = Request.Builder()
            .url(clean)
            .header("Accept", "image/*")
            .header("User-Agent", "ZanshinDesk-Android/${com.zanshin.desk.BuildConfig.VERSION_NAME}")
            .build()
        return try {
            client.newCall(request).execute().use { response ->
                if (!response.isSuccessful) return null
                val contentType = response.header("Content-Type").orEmpty().lowercase()
                if (contentType.isNotEmpty() &&
                    !contentType.startsWith("image/") &&
                    !contentType.startsWith("application/octet-stream")
                ) {
                    return null
                }
                val bytes = response.peekBody(maxBytes.toLong() + 1L).bytes()
                if (bytes.isEmpty() || bytes.size > maxBytes || !AvatarPolicy.looksLikeImage(bytes)) {
                    return null
                }
                store(clean, bytes)
                bytes
            }
        } catch (_: IOException) {
            null
        } catch (_: IllegalArgumentException) {
            null
        }
    }

    private fun store(url: String, bytes: ByteArray) {
        try {
            if (!dir.isDirectory && !dir.mkdirs()) return
            val target = fileFor(url)
            val tmp = File(dir, target.name + ".tmp")
            tmp.writeBytes(bytes)
            if (!tmp.renameTo(target)) {
                target.delete()
                if (!tmp.renameTo(target)) {
                    tmp.delete()
                }
            }
        } catch (_: IOException) {
            // Кэш на диске — best effort; свежие байты всё равно вернутся в UI.
        }
    }
}

private fun sharedAvatarClient(): OkHttpClient = OkHttpClient.Builder()
    .connectTimeout(10, TimeUnit.SECONDS)
    .readTimeout(15, TimeUnit.SECONDS)
    .callTimeout(20, TimeUnit.SECONDS)
    .build()
