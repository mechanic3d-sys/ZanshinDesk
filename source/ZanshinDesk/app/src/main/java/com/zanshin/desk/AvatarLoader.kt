package com.zanshin.desk

import android.content.Context
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.util.LruCache
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.platform.LocalContext
import java.io.File
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

/**
 * Асинхронная загрузка аватара: память -> диск -> HTTPS (GitHub/Yandex).
 * При любой ошибке возвращает null, и Avatar рисует аккуратный плейсхолдер.
 */
object AvatarLoader {
    private val memory = object : LruCache<String, Bitmap>(8 * 1024 * 1024) {
        override fun sizeOf(key: String, value: Bitmap): Int = value.byteCount.coerceAtLeast(1)
    }

    @Volatile
    private var cacheInstance: AvatarHttpCache? = null

    private fun cache(context: Context): AvatarHttpCache =
        cacheInstance ?: synchronized(this) {
            cacheInstance ?: AvatarHttpCache(
                File(context.applicationContext.cacheDir, "avatars")
            ).also { cacheInstance = it }
        }

    /** Мгновенный доступ к уже загруженному аватару (без сети и диска). */
    fun peek(url: String?): Bitmap? {
        val clean = url?.trim()?.takeIf { AvatarPolicy.isSupportedUrl(it) } ?: return null
        return memory.get(clean)
    }

    suspend fun load(context: Context, url: String?): Bitmap? = withContext(Dispatchers.IO) {
        val clean = url?.trim()?.takeIf { AvatarPolicy.isSupportedUrl(it) } ?: return@withContext null
        memory.get(clean)?.let { return@withContext it }
        val cache = cache(context)

        val cached = cache.cached(clean)
        if (cached != null) {
            val decoded = decode(cached)
            if (decoded != null) {
                memory.put(clean, decoded)
                return@withContext decoded
            }
            // Повреждённый файл: удаляем и пробуем скачать заново.
            cache.evict(clean)
        }

        val bytes = cache.fetch(clean) ?: return@withContext null
        val decoded = decode(bytes)
        if (decoded == null) {
            cache.evict(clean)
            return@withContext null
        }
        memory.put(clean, decoded)
        decoded
    }

    private fun decode(bytes: ByteArray): Bitmap? = runCatching {
        BitmapFactory.decodeByteArray(bytes, 0, bytes.size)
    }.getOrNull()
}

/**
 * Загружает аватар асинхронно и перерисовывает композабл по готовности.
 * Пока идут сеть/декодирование или при ошибке возвращает null.
 */
@Composable
fun rememberAvatarBitmap(url: String?): ImageBitmap? {
    val context = LocalContext.current
    var bitmap by remember(url) { mutableStateOf(AvatarLoader.peek(url)?.asImageBitmap()) }
    LaunchedEffect(url) {
        val loaded = AvatarLoader.load(context, url)
        bitmap = loaded?.asImageBitmap()
    }
    return bitmap
}
