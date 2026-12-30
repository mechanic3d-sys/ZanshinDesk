package com.zanshin.desk

import android.graphics.RuntimeShader
import android.os.Build
import androidx.annotation.RequiresApi
import androidx.compose.foundation.Canvas
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.*
import kotlin.math.sin

private const val SHADER = """
uniform float2 size;
uniform float t;
half4 main(float2 p) {
    float2 uv = p / size;
    float3 c = mix(float3(0.035, 0.047, 0.13), float3(0.02, 0.027, 0.08), uv.y);
    for (int i = 0; i < 3; i++) {
        float k = float(i);
        float y = 0.42 + 0.21 * k + 0.09 * sin(uv.x * 3.2 + t * (0.21 + 0.05 * k) + k * 2.0)
            + 0.04 * sin(uv.x * 6.0 - t * 0.13 + k);
        float d = uv.y - y;
        float glow = exp(-abs(d) * (d > 0.0 ? 11.0 : 48.0));
        float3 hue = mix(float3(0.14, 0.33, 1.0), float3(0.50, 0.20, 0.95),
            0.5 + 0.5 * sin(t * 0.11 + k * 1.7 + uv.x * 2.0));
        c += hue * glow * (0.30 + 0.08 * sin(t * 0.17 + k));
    }
    return half4(half3(c), 1.0);
}
"""

@Composable
fun AnimatedBackground(modifier: Modifier) {
    val time = remember { mutableFloatStateOf(0f) }
    LaunchedEffect(Unit) {
        val start = withFrameNanos { it }
        while (true) withFrameNanos { time.floatValue = (it - start) / 1e9f }
    }
    // time is read only while drawing, so frames do not recompose the UI
    if (Build.VERSION.SDK_INT >= 33) ShaderWaves(time, modifier) else PathWaves(time, modifier)
}

@RequiresApi(33)
@Composable
private fun ShaderWaves(time: FloatState, modifier: Modifier) {
    val shader = remember { RuntimeShader(SHADER) }
    val brush = remember { ShaderBrush(shader) }
    Canvas(modifier) {
        shader.setFloatUniform("size", size.width, size.height)
        shader.setFloatUniform("t", time.floatValue)
        drawRect(brush)
    }
}

@Composable
private fun PathWaves(time: FloatState, modifier: Modifier) = Canvas(modifier) {
    val t = time.floatValue
    drawRect(Color(0xFF080B22))
    repeat(3) { k ->
        val path = Path()
        for (i in 0..40) {
            val x = size.width * i / 40
            val y = size.height * (0.42f + 0.21f * k + 0.09f * sin(i * 0.08f + t * (0.21f + 0.05f * k) + k * 2))
            if (i == 0) path.moveTo(x, y) else path.lineTo(x, y)
        }
        path.lineTo(size.width, size.height)
        path.lineTo(0f, size.height)
        drawPath(path, Brush.verticalGradient(
            listOf(Color(0x554A5CFF), Color.Transparent),
            startY = size.height * (0.33f + 0.21f * k), endY = size.height * (0.7f + 0.21f * k)
        ))
    }
}
