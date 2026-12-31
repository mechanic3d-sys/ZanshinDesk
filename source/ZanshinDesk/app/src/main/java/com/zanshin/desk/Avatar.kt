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
