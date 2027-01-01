package com.zanshin.desk

import android.content.Context
import android.util.Log
import org.webrtc.SurfaceEglRenderer
import org.webrtc.SurfaceViewRenderer

/**
 * [SurfaceViewRenderer] always fills its own surface with the decoded frame
 * (cropping to the view's layout aspect). We size this view to the exact
 * display rectangle ourselves, so Fit/Fill/zoom are controlled by real view
 * bounds rather than by scaling a full-screen SurfaceView (separate surface
 * layers do not reliably follow View scale transforms).
 *
 * Stretch mode needs the decoded frame stretched across a view whose aspect
 * differs from the frame. Forcing the EglRenderer layout aspect to the decoded
 * frame aspect disables its internal cover-crop, so the full frame is sampled
 * across the view bounds and stretched as promised by Stretch.
 */
class ZanshinSurfaceViewRenderer(context: Context) : SurfaceViewRenderer(context) {
    private var forcedFrameAspect = 0f

    fun setFrameAspect(aspect: Float) {
        if (!aspect.isFinite() || aspect <= 0f) return
        if (aspect == forcedFrameAspect) return
        forcedFrameAspect = aspect
        applyFrameAspect()
    }

    override fun onLayout(changed: Boolean, left: Int, top: Int, right: Int, bottom: Int) {
        super.onLayout(changed, left, top, right, bottom)
        // SurfaceViewRenderer.onLayout resets the aspect to the view bounds;
        // reapply the decoded frame aspect afterwards.
        applyFrameAspect()
    }

    private fun applyFrameAspect() {
        if (forcedFrameAspect <= 0f) return
        try {
            val eglRenderer = eglRendererField?.get(this) as? SurfaceEglRenderer ?: return
            eglRenderer.setLayoutAspectRatio(forcedFrameAspect)
        } catch (error: Throwable) {
            Log.w(TAG, "Unable to apply frame aspect override", error)
        }
    }

    private companion object {
        const val TAG = "ZanshinRenderer"

        val eglRendererField = run {
            try {
                SurfaceViewRenderer::class.java.getDeclaredField("eglRenderer").apply {
                    isAccessible = true
                }
            } catch (error: Throwable) {
                null
            }
        }
    }
}
