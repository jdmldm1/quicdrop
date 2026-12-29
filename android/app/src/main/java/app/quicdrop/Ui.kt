package app.quicdrop

import android.content.Context
import android.content.res.ColorStateList
import android.content.res.Configuration
import android.graphics.Color
import android.graphics.Typeface
import android.graphics.drawable.Drawable
import android.graphics.drawable.GradientDrawable
import android.graphics.drawable.RippleDrawable
import android.text.SpannableString
import android.text.style.ForegroundColorSpan
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.widget.Button
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.Switch
import android.widget.TextView

enum class Kind { PRIMARY, SECONDARY, DANGER, TEXT }

/**
 * Small view toolkit so the screens look like one product. Everything is derived from the launcher
 * icon: its blue (#2740FC) to cyan (#05F8FE) gradient is the brand, with a light and a dark palette.
 */
class Ui(private val ctx: Context) {
    private val night =
        ctx.resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK == Configuration.UI_MODE_NIGHT_YES
    private fun c(v: Long) = v.toInt()

    val brand = c(0xFF2740FC)
    val brandMid = c(0xFF0198FE)
    val brand2 = c(0xFF05D8FD)
    val card = if (night) c(0xFF0F1630) else c(0xFFFFFFFF)
    val field = if (night) c(0xFF0A1026) else c(0xFFF7F9FE)
    val line = if (night) c(0xFF1F2A4D) else c(0xFFE1E7F5)
    val text = if (night) c(0xFFE9EEFF) else c(0xFF0C1431)
    val muted = if (night) c(0xFF94A0C4) else c(0xFF5B6785)
    val accent = if (night) c(0xFF7C93FF) else c(0xFF2740FC)
    val danger = if (night) c(0xFFFF6B76) else c(0xFFD92D3A)

    fun dp(n: Int) = (n * ctx.resources.displayMetrics.density + 0.5f).toInt()

    fun shape(fill: Int, radiusDp: Int, stroke: Int = 0): GradientDrawable = GradientDrawable().apply {
        setColor(fill)
        cornerRadius = dp(radiusDp).toFloat()
        if (stroke != 0) setStroke(dp(1), stroke)
    }

    /** The brand gradient, as in the icon: top-left blue to bottom-right cyan. */
    fun gradient(radiusDp: Int = 0): GradientDrawable =
        GradientDrawable(GradientDrawable.Orientation.TL_BR, intArrayOf(brand, brandMid, brand2))
            .apply { cornerRadius = dp(radiusDp).toFloat() }

    /** `color` with this opacity (0 to 255). */
    fun fade(color: Int, alpha: Int) = color and 0x00FFFFFF or (alpha shl 24)

    private fun ripple(content: Drawable, radiusDp: Int): Drawable =
        RippleDrawable(ColorStateList.valueOf(if (night) 0x33FFFFFF else 0x22000000), content, shape(Color.WHITE, radiusDp))

    // ------------------------------------------------------------ layout

    /** As wide as the parent, as tall as needed. */
    fun fullWidth(margins: LinearLayout.LayoutParams.() -> Unit = {}) =
        LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply(margins)

    /** Only as big as needed. */
    fun wrapped() = LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT)

    /** Views one above the other. */
    fun column(vararg views: View) = LinearLayout(ctx).apply {
        orientation = LinearLayout.VERTICAL
        views.forEach(::addView)
    }

    /** Buttons side by side, sharing the width. */
    fun row(vararg views: View) = LinearLayout(ctx).apply {
        views.forEachIndexed { i, view ->
            val share = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
            share.topMargin = dp(8)
            if (i > 0) share.marginStart = dp(8)
            addView(view, share)
        }
    }

    /** A rounded white (or dark navy) card with a heading, the container for each group of controls. */
    fun card(title: String, vararg views: View) = column(heading(title), *views).apply {
        background = shape(card, 20, line)
        elevation = dp(2).toFloat()
        setPadding(dp(18), dp(16), dp(18), dp(18))
        layoutParams = fullWidth { setMargins(dp(16), 0, dp(16), dp(14)) }
    }

    fun gap(h: Int) = View(ctx).apply { layoutParams = LinearLayout.LayoutParams(1, dp(h)) }

    // ------------------------------------------------------------ views

    fun style(b: Button, kind: Kind) {
        val r = 24
        when (kind) {
            Kind.PRIMARY -> { b.background = ripple(gradient(r), r); b.setTextColor(Color.WHITE) }
            Kind.SECONDARY -> { b.background = ripple(shape(Color.TRANSPARENT, r, accent), r); b.setTextColor(accent) }
            Kind.DANGER -> { b.background = ripple(shape(danger, r), r); b.setTextColor(Color.WHITE) }
            Kind.TEXT -> { b.background = ripple(shape(Color.TRANSPARENT, r), r); b.setTextColor(accent) }
        }
    }

    fun button(label: String, kind: Kind = Kind.SECONDARY, onClick: () -> Unit) = Button(ctx).apply {
        this.text = label
        isAllCaps = false
        textSize = 14.5f
        typeface = MEDIUM
        stateListAnimator = null
        minHeight = dp(46); minimumHeight = dp(46); minWidth = 0; minimumWidth = 0
        setPadding(dp(18), 0, dp(18), 0)
        style(this, kind)
        setOnClickListener { onClick() }
        layoutParams = fullWidth { topMargin = dp(8) }
    }

    fun heading(t: String) = TextView(ctx).apply {
        text = t.uppercase(); textSize = 12f; letterSpacing = 0.08f; setTextColor(accent)
        typeface = BOLD
        setPadding(0, 0, 0, dp(8))
    }

    fun note(t: String) = TextView(ctx).apply { text = t; textSize = 13f; setTextColor(muted); setLineSpacing(0f, 1.12f) }

    fun label(t: String, sp: Float = 16f) = TextView(ctx).apply { text = t; textSize = sp; setTextColor(this@Ui.text) }

    fun mono(t: String) = TextView(ctx).apply {
        text = t; textSize = 11f; typeface = Typeface.MONOSPACE; setTextColor(muted); setTextIsSelectable(true)
    }

    fun toggle(label: String, on: Boolean, changed: (Boolean) -> Unit) = Switch(ctx).apply {
        text = label; textSize = 14.5f; setTextColor(this@Ui.text); isChecked = on
        setPadding(0, dp(10), 0, dp(10))
        val states = arrayOf(intArrayOf(android.R.attr.state_checked), intArrayOf())
        thumbTintList = ColorStateList(states, intArrayOf(accent, if (night) c(0xFF6B7699) else c(0xFFB4BED8)))
        trackTintList = ColorStateList(states, intArrayOf(fade(accent, 0x66), line))
        setOnCheckedChangeListener { _, v -> changed(v) }
    }

    fun input(hintText: String, value: String = "") = EditText(ctx).apply {
        hint = hintText; setText(value); setSingleLine()
        textSize = 14.5f; setTextColor(this@Ui.text); setHintTextColor(muted)
        background = shape(field, 12, line)
        setPadding(dp(14), dp(12), dp(14), dp(12))
        layoutParams = fullWidth { topMargin = dp(8) }
    }

    /** A pill like "● Receiving" for the header. */
    fun pill(t: String, dot: Long) = TextView(ctx).apply {
        text = SpannableString("●  $t").apply { setSpan(ForegroundColorSpan(c(dot)), 0, 1, 0) }
        textSize = 12f; setTextColor(Color.WHITE)
        typeface = MEDIUM
        background = shape(0x33FFFFFF, 16, 0x55FFFFFF)
        setPadding(dp(12), dp(6), dp(12), dp(6))
        gravity = Gravity.CENTER
    }

    companion object {
        val MEDIUM: Typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
        val BOLD: Typeface = Typeface.create("sans-serif-medium", Typeface.BOLD)
    }
}
