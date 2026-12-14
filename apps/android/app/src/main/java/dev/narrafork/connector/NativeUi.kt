package dev.narrafork.connector

import android.animation.ValueAnimator
import android.app.Activity
import android.app.AlertDialog
import android.content.Context
import android.content.res.ColorStateList
import android.content.res.Configuration
import android.graphics.Color
import android.graphics.Typeface
import android.graphics.drawable.Drawable
import android.graphics.drawable.GradientDrawable
import android.graphics.drawable.RippleDrawable
import android.graphics.drawable.StateListDrawable
import android.os.Build
import android.text.InputFilter
import android.text.InputType
import android.util.TypedValue
import android.view.ContextThemeWrapper
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.view.WindowManager
import android.view.accessibility.AccessibilityNodeInfo
import android.view.animation.DecelerateInterpolator
import android.widget.*
import java.util.Locale

internal class NativeUi(val a: Activity) {
    var language = "system"
    var theme = "system"
    var reduceMotion = false

    fun t(cn: String, en: String) =
        if (language == "zh" || language.startsWith("zh-") ||
            (language == "system" && Locale.getDefault().language == "zh")) cn else en

    private val dark: Boolean
        get() = theme == "dark" || (theme == "system" &&
            a.resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK == Configuration.UI_MODE_NIGHT_YES)

    private class Palette(
        val paper: Int, val surface: Int, val ink: Int, val quiet: Int, val accent: Int,
        val onAccent: Int, val tint: Int, val line: Int, val danger: Int, val dangerTint: Int,
    )

    private companion object {
        val day = Palette(
            0xfff5f7fb.toInt(), Color.WHITE, 0xff202c42.toInt(), 0xff56647d.toInt(), 0xff315ac3.toInt(),
            Color.WHITE, 0xffe8efff.toInt(), 0xffdbe1ec.toInt(), 0xff913d28.toInt(), 0xfff9e9e2.toInt(),
        )
        val night = Palette(
            0xff171d29.toInt(), 0xff202838.toInt(), 0xffeff3fa.toInt(), 0xffbfcae0.toInt(), 0xffadc2ff.toInt(),
            0xff17274c.toInt(), 0xff243a68.toInt(), 0xff3b485d.toInt(), 0xffffb59e.toInt(), 0xff452d27.toInt(),
        )
        val medium: Typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
    }

    private val colors get() = if (dark) night else day
    val paper get() = colors.paper
    val surface get() = colors.surface
    val ink get() = colors.ink
    val quiet get() = colors.quiet
    val accent get() = colors.accent
    val line get() = colors.line
    val tint get() = colors.tint
    private val lightControls by lazy { ContextThemeWrapper(a, android.R.style.Theme_Material_Light_NoActionBar) }
    private val darkControls by lazy { ContextThemeWrapper(a, android.R.style.Theme_Material_NoActionBar) }
    val controlContext: Context get() = if (dark) darkControls else lightControls

    fun dp(n: Int) = (a.resources.displayMetrics.density * n + 0.5f).toInt()

    fun finishSettingsMotion(view: View) {
        view.animate().cancel()
        view.animate().withStartAction(null).withEndAction(null).setListener(null)
        view.alpha = 1f; view.translationY = 0f
    }

    /** Drawing properties only: no hiding, focus changes, layout animation or accessibility-tree changes. */
    fun settingsMotion(view: View, userAction: Boolean, confirmedSaved: Boolean, reduceMotionNow: Boolean, current: () -> Boolean) {
        finishSettingsMotion(view)
        if (!current() || !view.isAttachedToWindow || !view.isShown) return
        val systemAnimations = runCatching { ValueAnimator.areAnimatorsEnabled() }.getOrDefault(false)
        if (!SettingsCatalog.motionAllowed(userAction, confirmedSaved, reduceMotion || reduceMotionNow, systemAnimations)) return
        view.alpha = 0.94f; view.translationY = dp(4).toFloat()
        view.animate().alpha(1f).translationY(0f).setDuration(150L).setInterpolator(DecelerateInterpolator())
            .withEndAction { view.alpha = 1f; view.translationY = 0f }.start()
    }

    private fun shape(fill: Int, radius: Int, stroke: Int? = null, width: Int = 1) =
        GradientDrawable().apply {
            setColor(fill)
            cornerRadius = dp(radius).toFloat()
            if (stroke != null) setStroke(dp(width), stroke)
        }

    private fun actionable(fill: Int, radius: Int, ring: Int = accent): Drawable {
        val states = StateListDrawable().apply {
            addState(intArrayOf(android.R.attr.state_focused), shape(fill, radius, ring, 2))
            if (reduceMotion) addState(intArrayOf(android.R.attr.state_pressed), shape(fill, radius, ring, 2))
            addState(intArrayOf(), shape(fill, radius))
        }
        if (reduceMotion) return states
        val wash = (ring and 0x00ffffff) or 0x29000000
        return RippleDrawable(ColorStateList.valueOf(wash), states, shape(Color.WHITE, radius))
    }

    fun column() = LinearLayout(a).apply { orientation = LinearLayout.VERTICAL }

    fun row() = LinearLayout(a).apply {
        orientation = LinearLayout.HORIZONTAL
        gravity = Gravity.CENTER_VERTICAL
    }

    fun toolbar() = row().apply {
        setBackgroundColor(surface)
        minimumHeight = dp(56)
        setPaddingRelative(dp(8), dp(2), dp(8), dp(2))
    }

    private val compact get() = a.resources.configuration.let { it.screenWidthDp < 360 || it.fontScale > 1.2f }
    private val inset get() = dp(if (compact) 12 else 16)

    fun panel() = column().apply {
        background = shape(surface, 12, line)
        setPadding(inset, dp(12), inset, dp(12))
    }

    /** Dividers follow the visible rows, including when filtered settings are replaced in place. */
    fun listPanel() = column().apply {
        background = shape(surface, 12, line)
        setPadding(dp(1), dp(1), dp(1), dp(1))
        dividerDrawable = shape(line, 0).apply { setSize(1, dp(1)) }
        dividerPadding = dp(12)
        showDividers = LinearLayout.SHOW_DIVIDER_MIDDLE
    }

    fun gap(p: LinearLayout, height: Int) {
        p.addView(Space(a), LinearLayout.LayoutParams(1, dp(height)))
    }

    fun text(s: String, size: Int = 15, bold: Boolean = false, muted: Boolean = false) =
        TextView(controlContext).apply {
            text = s
            setTextSize(TypedValue.COMPLEX_UNIT_SP, size.toFloat())
            setTextColor(if (muted) quiet else ink)
            if (bold) typeface = medium
            setPadding(0, dp(2), 0, dp(2))
            setLineSpacing(dp(1).toFloat(), 1f)
            gravity = Gravity.START or Gravity.CENTER_VERTICAL
        }

    private fun markHeading(v: TextView) = v.apply {
        if (Build.VERSION.SDK_INT >= 28) isAccessibilityHeading = true
    }

    fun heading(s: String) = markHeading(text(s, if (compact) 23 else 26, true)).apply {
        setPadding(0, 0, 0, dp(4))
    }

    fun section(s: String) = markHeading(text(s, 17, true)).apply {
        setPadding(0, dp(14), 0, dp(6))
    }

    fun note(s: String, warning: Boolean = false) = text(s, 14).apply {
        styleNote(this, warning)
    }

    fun styleNote(view: TextView, warning: Boolean) = with(view) {
        setTextColor(if (warning) colors.danger else ink)
        background = shape(if (warning) colors.dangerTint else tint, 10)
        setPadding(dp(12), dp(9), dp(12), dp(9))
    }

    enum class ConnectionMark { INACTIVE, SELECTED, VERIFIED, ATTENTION }

    /** The glyph is supplementary. The text always identifies the actual connection state. */
    fun connectionState(label: String, mark: ConnectionMark) = row().apply {
        val signal = View(a).apply {
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
            background = when (mark) {
                ConnectionMark.INACTIVE -> shape(Color.TRANSPARENT, 8, quiet)
                ConnectionMark.SELECTED -> shape(tint, 8, accent, 2)
                ConnectionMark.VERIFIED -> shape(accent, 8)
                ConnectionMark.ATTENTION -> shape(colors.danger, 1)
            }
            if (mark == ConnectionMark.ATTENTION) rotation = 45f
        }
        addView(signal, LinearLayout.LayoutParams(dp(8), dp(8)).apply { marginEnd = dp(8) })
        addView(text(label, 14, bold = true).also(::stretch))
    }

    fun transportWarning(url: String) =
        if (MountPolicy.networkUri(url)?.scheme.equals("http", true))
            note(t("HTTP 明文连接：账号和内容可能被读取或修改。",
                "Unencrypted HTTP: account data and content may be read or changed."), warning = true)
        else null

    fun wrapLabel(view: TextView) = with(view) {
        isSingleLine = false
        maxLines = Int.MAX_VALUE
        ellipsize = null
    }

    private fun actionButton(s: String, fill: Int, foreground: Int, tap: () -> Unit) =
        Button(controlContext, null, android.R.attr.borderlessButtonStyle).apply {
            text = s
            isAllCaps = false
            letterSpacing = 0f
            typeface = medium
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 15f)
            stateListAnimator = null
            backgroundTintList = null
            val disabled = if (fill == accent) colors.onAccent else quiet
            setTextColor(ColorStateList(arrayOf(intArrayOf(-android.R.attr.state_enabled), intArrayOf()),
                intArrayOf((disabled and 0x00ffffff) or 0x99000000.toInt(), foreground)))
            background = actionable(fill, 10, foreground)
            minHeight = dp(48)
            minimumHeight = dp(48)
            minWidth = dp(48)
            minimumWidth = dp(48)
            wrapLabel(this)
            gravity = Gravity.CENTER
            setPadding(dp(12), dp(8), dp(12), dp(8))
            setOnClickListener { tap() }
        }

    fun button(s: String, tap: () -> Unit) = actionButton(s, Color.TRANSPARENT, accent, tap)
    fun primary(s: String, tap: () -> Unit) = actionButton(s, accent, colors.onAccent, tap)
    fun destructive(s: String, tap: () -> Unit) = actionButton(s, Color.TRANSPARENT, colors.danger, tap)

    fun icon(id: Int, label: String, tap: () -> Unit) =
        ImageButton(controlContext, null, android.R.attr.borderlessButtonStyle).apply {
            setImageResource(id)
            imageTintList = ColorStateList.valueOf(accent)
            contentDescription = label
            tooltipText = label
            background = actionable(Color.TRANSPARENT, 8)
            layoutParams = LinearLayout.LayoutParams(dp(48), dp(48))
            setPadding(dp(12), dp(12), dp(12), dp(12))
            setOnClickListener { tap() }
        }

    /** One focus stop for a title, its current value/summary, and the disclosure affordance. */
    fun entry(title: String, summary: String, tap: () -> Unit) = entry(title, summary, false, tap)

    fun entry(title: String, summary: String, unread: Boolean, tap: () -> Unit): View = row().apply {
        minimumHeight = dp(56)
        setPaddingRelative(dp(12), dp(9), dp(10), dp(9))
        background = actionable(surface, 11)
        val info = column().apply {
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO_HIDE_DESCENDANTS
            addView(text(title, 16, true))
            if (summary.isNotBlank()) addView(text(summary, 14, bold = unread, muted = true).apply {
                if (unread) setTextColor(accent)
            })
        }
        stretch(info)
        addView(info)
        val disclosure = text(if (a.resources.configuration.layoutDirection == View.LAYOUT_DIRECTION_RTL) "‹" else "›", 22, muted = true)
        disclosure.importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
        disclosure.setPaddingRelative(dp(8), 0, dp(2), 0)
        addView(disclosure)
        contentDescription = if (summary.isBlank()) title else "$title, $summary"
        isFocusable = true
        accessibilityDelegate = object : View.AccessibilityDelegate() {
            override fun onInitializeAccessibilityNodeInfo(host: View, info: AccessibilityNodeInfo) {
                super.onInitializeAccessibilityNodeInfo(host, info)
                info.className = Button::class.java.name
            }
        }
        setOnClickListener { tap() }
    }

    fun stretch(v: View) {
        v.layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
    }

    fun rule(p: LinearLayout) {
        p.addView(View(a).apply {
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
            setBackgroundColor(line)
        }, -1, dp(1))
    }

    fun page(p: LinearLayout): LinearLayout {
        val inner = column().apply {
            val top = if (resources.configuration.screenHeightDp < 420) 8 else 12
            setPadding(inset, dp(top), inset, dp(24))
        }
        // Keep the reader's direct scroll parent; only the outer gutters grow on wide devices.
        val scroll = object : ScrollView(a) {
            override fun onSizeChanged(w: Int, h: Int, oldw: Int, oldh: Int) {
                super.onSizeChanged(w, h, oldw, oldh)
                val gutter = ((w - dp(720)) / 2).coerceAtLeast(0)
                if (paddingLeft != gutter) setPadding(gutter, 0, gutter, 0)
            }
        }.apply {
            isFillViewport = true
            isSaveEnabled = false
            addView(inner)
        }
        p.addView(scroll, LinearLayout.LayoutParams(-1, 0, 1f))
        return inner
    }

    fun field(
        hint: String,
        value: String = "",
        type: Int = InputType.TYPE_CLASS_TEXT,
        max: Int = 256,
    ) = EditText(controlContext).apply {
        isSingleLine = true
        // Applying the input type last keeps Android's password transformation in place.
        inputType = type
        this.hint = hint
        setText(value)
        setTextColor(ink)
        setHintTextColor(quiet)
        setTextSize(TypedValue.COMPLEX_UNIT_SP, 16f)
        minimumHeight = dp(48)
        backgroundTintList = null
        background = StateListDrawable().apply {
            addState(intArrayOf(-android.R.attr.state_enabled), shape(paper, 10, line))
            addState(intArrayOf(android.R.attr.state_focused), shape(surface, 10, accent, 2))
            addState(intArrayOf(), shape(surface, 10, quiet))
        }
        setPaddingRelative(dp(12), dp(8), dp(12), dp(8))
        isSaveEnabled = false
        importantForAutofill = View.IMPORTANT_FOR_AUTOFILL_NO
        filters = arrayOf(InputFilter.LengthFilter(max))
    }

    fun addField(form: LinearLayout, label: String, input: EditText, help: String? = null) {
        if (input.id == View.NO_ID) input.id = View.generateViewId()
        form.addView(text(label, 14, true).apply { labelFor = input.id })
        if (help != null) form.addView(text(help, 14, muted = true))
        gap(form, 3)
        form.addView(input)
    }

    fun option(view: CompoundButton, label: String) = with(view) {
        text = label
        isAllCaps = false
        wrapLabel(this)
        isSaveEnabled = false
        val disabled = intArrayOf(-android.R.attr.state_enabled)
        val checked = arrayOf(disabled, intArrayOf(android.R.attr.state_checked), intArrayOf())
        val mark = ColorStateList(checked, intArrayOf(line, accent, quiet))
        setTextColor(ColorStateList(arrayOf(disabled, intArrayOf()), intArrayOf(quiet, ink)))
        if (this is Switch) {
            typeface = medium
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 16f)
            switchPadding = dp(10)
            thumbTintList = mark
            trackTintList = ColorStateList(checked, intArrayOf(paper, tint, line))
            setPaddingRelative(0, dp(5), 0, dp(5))
        } else {
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 15f)
            buttonTintList = mark
            setPaddingRelative(dp(5), dp(6), dp(4), dp(6))
        }
        minHeight = dp(48)
        minimumHeight = dp(48)
    }

    fun dialogBuilder() = AlertDialog.Builder(controlContext)

    /** Keep long headings in the same scrollable region as their fields when the IME reduces height. */
    fun formDialog(title: String, content: View): AlertDialog.Builder {
        val body = column().apply {
            val padding = dp(if (compact) 16 else 20)
            setPadding(padding, dp(16), padding, dp(8))
            addView(markHeading(text(title, 20, true)))
            gap(this, 8)
            addView(content)
        }
        return dialogBuilder().setView(ScrollView(controlContext).apply {
            isSaveEnabled = false
            if (Build.VERSION.SDK_INT >= 28) accessibilityPaneTitle = title
            addView(body)
        })
    }

    fun confirm(title: String, body: String, yes: String, act: () -> Unit) = dialog(
        formDialog(title, text(body))
            .setPositiveButton(yes) { _, _ -> act() }
            .setNegativeButton(t("取消", "Cancel"), null)
    )

    fun prompt(
        title: String,
        hint: String,
        value: String = "",
        type: Int = InputType.TYPE_CLASS_TEXT,
        max: Int = 256,
        act: (String) -> Unit,
    ) {
        val f = field(hint, value, type, max)
        dialog(formDialog(title, f)
            .setNegativeButton(t("取消", "Cancel"), null)
            .setPositiveButton(t("确定", "OK")) { _, _ -> act(f.text.toString().trim()) })
    }

    fun dialog(b: AlertDialog.Builder): AlertDialog = b.create().also { d ->
        d.window?.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        d.show()
        for (which in listOf(AlertDialog.BUTTON_POSITIVE, AlertDialog.BUTTON_NEGATIVE, AlertDialog.BUTTON_NEUTRAL)) {
            d.getButton(which)?.apply {
                setTextColor(accent)
                isAllCaps = false
                wrapLabel(this)
                minimumHeight = dp(48)
                minHeight = dp(48)
                setPaddingRelative(dp(10), dp(6), dp(10), dp(6))
            }
        }
    }

    @Suppress("DEPRECATION")
    fun paintWindow() {
        a.window.statusBarColor = surface
        a.window.navigationBarColor = paper
        val light = View.SYSTEM_UI_FLAG_LIGHT_STATUS_BAR or View.SYSTEM_UI_FLAG_LIGHT_NAVIGATION_BAR
        val decor = a.window.decorView
        decor.systemUiVisibility = (decor.systemUiVisibility and light.inv()) or (if (dark) 0 else light)
    }
}
