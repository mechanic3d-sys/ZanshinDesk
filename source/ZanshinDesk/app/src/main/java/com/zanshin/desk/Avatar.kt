package com.zanshin.desk

import android.content.Context
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.util.LruCache
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Person
import androidx.compose.material3.Icon
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.produceState
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import java.io.File
import java.util.concurrent.TimeUnit
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import okhttp3.Cache
import okhttp3.CacheControl
import okhttp3.OkHttpClient
import okhttp3.Request

/**
 * Загрузка аватарок с кэшем в памяти и на диске. Отдельный OkHttp-клиент без
 * заголовка Authorization: токены ZanshinDesk не уходят на сторонние хосты.
 */
private object AvatarLoader {
    private const val MAX_BYTES = 2L * 1024 * 1024
    private val memory = LruCache<String, Bitmap>(8)
    private var client: OkHttpClient? = null

    @Synchronized
    private fun client(context: Context): OkHttpClient = client ?: OkHttpClient.Builder()
        .cache(Cache(File(context.cacheDir, "avatars"), 5L * 1024 * 1024))
        .callTimeout(20, TimeUnit.SECONDS)
        .build()
        .also { client = it }

    suspend fun load(context: Context, url: String): Bitmap? {
        memory.get(url)?.let { return it }
        return withContext(Dispatchers.IO) {
            val http = client(context.applicationContext)
            // Сеть, а при её отсутствии — устаревшая копия из кэша.
            val bitmap = fetch(http, url, null) ?: fetch(http, url, CacheControl.FORCE_CACHE)
            bitmap?.also { memory.put(url, it) }
        }
    }

    private fun fetch(http: OkHttpClient, url: String, cache: CacheControl?): Bitmap? = runCatching {
        val request = Request.Builder().url(url).apply { if (cache != null) cacheControl(cache) }.build()
        check(request.url.isHttps)
        http.newCall(request).execute().use { response ->
            val body = response.body
            if (!response.isSuccessful || body == null || body.contentLength() > MAX_BYTES) return@use null
            val source = body.source()
            if (source.request(MAX_BYTES + 1)) return@use null
            val bytes = source.readByteArray()
            val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
            BitmapFactory.decodeByteArray(bytes, 0, bytes.size, bounds)
            var sample = 1
            while (maxOf(bounds.outWidth, bounds.outHeight) / sample > 512) sample *= 2
            BitmapFactory.decodeByteArray(bytes, 0, bytes.size, BitmapFactory.Options().apply { inSampleSize = sample })
        }
    }.getOrNull()
}

@Composable
fun Avatar(size: Dp, user: User?, modifier: Modifier = Modifier) {
    val context = LocalContext.current
    val github = user?.githubSession
    val url = if (github != null) github.avatarUrl else user?.picture
    // Ключи сбрасывают картинку при смене аккаунта.
    val bitmap by produceState<Bitmap?>(null, user?.id, url) {
        value = null
        value = url?.let { AvatarLoader.load(context, it) }
    }
    Box(modifier.size(size)) {
        Box(
            Modifier.fillMaxSize().clip(CircleShape)
                .background(Brush.linearGradient(listOf(Accent, Color(0xFF6B3FD4)))),
            Alignment.Center
        ) {
            val image = bitmap
            if (image != null) {
                Image(image.asImageBitmap(), "Аватар", Modifier.fillMaxSize(), contentScale = ContentScale.Crop)
            } else {
                Icon(Icons.Rounded.Person, "Аватар", Modifier.size(size * .65f), Color.White)
            }
        }
        if (github != null) {
            Box(
                Modifier.align(Alignment.BottomEnd).size(size * .34f).clip(CircleShape)
                    .background(Color(0xFF12163A)).border(1.dp, Color.White, CircleShape),
                Alignment.Center
            ) {
                Text("GH", color = Color.White, fontSize = (size.value * .14f).sp, fontWeight = FontWeight.Bold)
            }
        }
    }
}
