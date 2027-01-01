package com.rustsec.client

import android.content.Context
import android.content.res.ColorStateList
import android.graphics.Color
import android.graphics.Typeface
import android.graphics.drawable.ColorDrawable
import android.graphics.drawable.Drawable
import android.graphics.drawable.GradientDrawable
import android.graphics.drawable.RippleDrawable
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.TextView

// The same colours as on the PC.
const val WHITE = 0xFFF4F4F5.toInt()
const val GREY = 0xFFA3A4A9.toInt()
const val ORANGE = 0xFFFF6B3D.toInt()
/** For text on orange. */
const val INK = 0xFF26100A.toInt()
const val RED = 0xFFF2505B.toInt()
/** For bars, menus and fields. */
const val DARK = 0xFF1B1C1E.toInt()
const val CARD = 0xFF313235.toInt()
const val EDGE = 0xFF434448.toInt()

val LIGHT: Typeface = Typeface.create("sans-serif-light", Typeface.NORMAL)

fun Context.dp(v: Int): Int = (v * resources.displayMetrics.density).toInt()

fun Context.box(fill: Int, edge: Int, radius: Int): GradientDrawable = GradientDrawable().apply {
    setColor(fill)
    cornerRadius = dp(radius).toFloat()
    setStroke(dp(1), edge)
}

/** Lights up where it is touched. */
fun touchable(ground: Drawable?): Drawable =
    RippleDrawable(ColorStateList.valueOf(0x40FFFFFF), ground, if (ground == null) ColorDrawable(Color.WHITE) else null)

fun Context.label(words: CharSequence, size: Float, colour: Int = WHITE): TextView = TextView(this).apply {
    text = words
    textSize = size
    setTextColor(colour)
}

/** A picture of the app. The icons are white and can take any colour. */
fun Context.picture(id: Int, width: Int, height: Int = width, colour: Int? = null): ImageView = ImageView(this).apply {
    setImageResource(id)
    if (colour != null) setColorFilter(colour)
    layoutParams = LinearLayout.LayoutParams(dp(width), dp(height))
}
