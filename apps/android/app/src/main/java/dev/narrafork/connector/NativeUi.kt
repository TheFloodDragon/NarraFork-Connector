package dev.narrafork.connector

import android.animation.ValueAnimator
import android.app.Activity
import android.app.AlertDialog
import android.content.Context
import android.content.res.ColorStateList
import android.content.res.Configuration
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.ColorFilter
import android.graphics.Paint
import android.graphics.PixelFormat
import android.graphics.Typeface
import android.graphics.drawable.LayerDrawable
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
        val selected: Int, val selectedTint: Int, val inset: Int,
    )

    private companion object {
        val day = Palette(
            0xfff5f7fb.toInt(), Color.WHITE, 0xff202c42.toInt(), 0xff56647d.toInt(), 0xff315ac3.toInt(),
            Color.WHITE, 0xffe8efff.toInt(), 0xffdbe1ec.toInt(), 0xff884f17.toInt(), 0xfffcf2e4.toInt(),
            0xff237057.toInt(), 0xffe5f4ec.toInt(), 0xffedf0f6.toInt(),
        )
        val night = Palette(
            0xff171d29.toInt(), 0xff202838.toInt(), 0xffeff3fa.toInt(), 0xffbfcae0.toInt(), 0xffadc2ff.toInt(),
            0xff17274c.toInt(), 0xff243a68.toInt(), 0xff3b485d.toInt(), 0xffffd1a0.toInt(), 0xff45342b.toInt(),
            0xffa4dfc6.toInt(), 0xff26423d.toInt(), 0xff2b3548.toInt(),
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
        val marker = if (warning) colors.danger else accent
        setTextColor(if (warning) marker else ink)
        background = LayerDrawable(arrayOf(shape(if (warning) colors.dangerTint else tint, 6), shape(marker, 1))).apply {
            setLayerWidth(1, dp(3))
            setLayerGravity(1, Gravity.START or Gravity.FILL_VERTICAL)
        }
        setPaddingRelative(dp(14), dp(9), dp(12), dp(9))
    }

    /** A small, text-labelled status chip; color supplements rather than replaces the state. */
    fun tag(s: String, positive: Boolean = false) = text(s, 14, bold = positive).apply {
        setTextColor(if (positive) colors.selected else quiet)
        background = shape(if (positive) colors.selectedTint else colors.inset, 6)
        setPaddingRelative(dp(8), dp(4), dp(8), dp(4))
    }

    /** Message author, time and each selectable block stay separate for assistive reading. */
    fun messageBubble(role: String, time: String): LinearLayout {
        val user = role == "user"
        val author = when (role) {
            "user" -> t("用户", "User")
            "assistant" -> t("叙述者", "Narrator")
            "system" -> t("系统", "System")
            "tool" -> t("工具", "Tool")
            else -> t("消息", "Message")
        }
        return column().apply {
            background = shape(if (user) tint else surface, 12, if (user) tint else line)
            setPaddingRelative(dp(12), dp(9), dp(12), dp(10))
            layoutParams = LinearLayout.LayoutParams(-1, -2).apply {
                val gutter = dp(if (compact) 10 else 24)
                if (user) marginStart = gutter else marginEnd = gutter
                topMargin = dp(10)
            }
            val meta = if (time.isBlank()) author else "$author · $time"
            addView(text(meta, 14, true).apply { setTextColor(if (user) accent else quiet) })
        }
    }

    fun messageText(s: String) = text(s, 16).apply {
        setLineSpacing(dp(2).toFloat(), 1.08f)
        setTextIsSelectable(true)
        isSaveEnabled = false
        importantForAutofill = View.IMPORTANT_FOR_AUTOFILL_NO
    }

    enum class ConnectionMark { INACTIVE, SELECTED, VERIFIED, ATTENTION }

    /** The glyph is supplementary. The text always identifies the actual connection state. */
    fun connectionState(label: String, mark: ConnectionMark) = row().apply {
        val signal = View(a).apply {
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
            background = when (mark) {
                ConnectionMark.INACTIVE -> shape(Color.TRANSPARENT, 8, quiet)
                ConnectionMark.SELECTED -> shape(colors.selectedTint, 8, colors.selected, 2)
                ConnectionMark.VERIFIED -> shape(colors.selected, 8)
                ConnectionMark.ATTENTION -> shape(colors.danger, 1)
            }
            if (mark == ConnectionMark.ATTENTION) rotation = 45f
        }
        addView(signal, LinearLayout.LayoutParams(dp(8), dp(8)).apply { marginEnd = dp(8) })
        val selected = mark == ConnectionMark.SELECTED || mark == ConnectionMark.VERIFIED
        addView(tag(label, selected).apply {
            if (mark == ConnectionMark.ATTENTION) {
                setTextColor(colors.danger)
                background = shape(colors.dangerTint, 6)
            }
        }, ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT)
    }

    fun transportWarning(server: Server) = if (server.warnHttp) transportWarning() else null

    fun transportWarning() = note(t("HTTP 明文连接：账号和内容可能被读取或修改。",
        "Unencrypted HTTP: account data and content may be read or changed."), warning = true)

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

    /** Stack actions rather than narrowing their labels on phones with large system fonts. */
    fun actionGroup(parent: LinearLayout, vararg actions: View) {
        val across = !compact && a.resources.configuration.screenWidthDp >= 400
        val group = if (across) row() else column()
        for (view in actions) {
            val params = if (across) LinearLayout.LayoutParams(0, -2, 1f) else LinearLayout.LayoutParams(-1, -2)
            if (across && group.childCount > 0) params.marginStart = dp(6)
            group.addView(view, params)
        }
        parent.addView(group)
    }

    fun button(s: String, tap: () -> Unit) = actionButton(s, Color.TRANSPARENT, accent, tap)
    fun primary(s: String, tap: () -> Unit) = actionButton(s, accent, colors.onAccent, tap)
    fun destructive(s: String, tap: () -> Unit) = actionButton(s, Color.TRANSPARENT, colors.danger, tap)

    /** Shared 24-unit stroke grid for toolbar actions and directory navigation. */
    private enum class Symbol { BACK, ADD, SETTINGS, SERVERS, MORE, CLOSE, SEARCH, APPEARANCE, NETWORK, WINDOWS, SYNC, ALERTS, STORAGE, ABOUT }

    private fun glyph(symbol: Symbol, size: Int = 22, tintColor: Int = ink) = object : Drawable() {
        private val stroke = Paint(Paint.ANTI_ALIAS_FLAG).apply {
            color = tintColor
            style = Paint.Style.STROKE
            strokeWidth = 1.9f
            strokeJoin = Paint.Join.ROUND
            strokeCap = Paint.Cap.ROUND
        }
        override fun getIntrinsicWidth() = dp(size)
        override fun getIntrinsicHeight() = dp(size)
        override fun setAlpha(value: Int) { stroke.alpha = value; invalidateSelf() }
        override fun setColorFilter(filter: ColorFilter?) { stroke.colorFilter = filter; invalidateSelf() }
        @Suppress("DEPRECATION") override fun getOpacity() = PixelFormat.TRANSLUCENT
        override fun draw(canvas: Canvas) = with(canvas) {
            val checkpoint = save()
            translate(bounds.left.toFloat(), bounds.top.toFloat())
            scale(bounds.width() / 24f, bounds.height() / 24f)
            fun line(x: Int, y: Int, right: Int, bottom: Int) = drawLine(x.toFloat(), y.toFloat(), right.toFloat(), bottom.toFloat(), stroke)
            fun rect(left: Int, top: Int, right: Int, bottom: Int) = drawRoundRect(left.toFloat(), top.toFloat(), right.toFloat(), bottom.toFloat(), 2f, 2f, stroke)
            fun circle(x: Int, y: Int, r: Float) = drawCircle(x.toFloat(), y.toFloat(), r, stroke)
            when (symbol) {
                Symbol.BACK -> {
                    if (a.resources.configuration.layoutDirection == View.LAYOUT_DIRECTION_RTL) scale(-1f, 1f, 12f, 12f)
                    line(4, 12, 20, 12); line(4, 12, 11, 5); line(4, 12, 11, 19)
                }
                Symbol.ADD -> { line(4, 12, 20, 12); line(12, 4, 12, 20) }
                Symbol.SETTINGS -> {
                    line(3, 7, 7, 7); circle(10, 7, 2.6f); line(13, 7, 21, 7)
                    line(3, 17, 12, 17); circle(15, 17, 2.6f); line(18, 17, 21, 17)
                }
                Symbol.SERVERS -> { rect(3, 3, 21, 10); rect(3, 14, 21, 21); line(7, 6, 7, 7); line(7, 17, 7, 18) }
                Symbol.MORE -> { circle(5, 12, 0.9f); circle(12, 12, 0.9f); circle(19, 12, 0.9f) }
                Symbol.CLOSE -> { line(5, 5, 19, 19); line(5, 19, 19, 5) }
                Symbol.SEARCH -> { circle(10, 10, 7f); line(15, 15, 21, 21) }
                Symbol.APPEARANCE -> { circle(12, 12, 9f); drawArc(3f, 3f, 21f, 21f, 90f, 180f, true, stroke) }
                Symbol.NETWORK -> {
                    rect(9, 2, 15, 8); rect(2, 16, 8, 22); rect(16, 16, 22, 22)
                    line(12, 8, 12, 12); line(5, 12, 19, 12); line(5, 12, 5, 16); line(19, 12, 19, 16)
                }
                Symbol.WINDOWS -> { rect(2, 3, 22, 17); line(12, 17, 12, 21); line(8, 21, 16, 21) }
                Symbol.SYNC -> {
                    drawArc(4f, 4f, 20f, 20f, 202f, 136f, false, stroke)
                    drawArc(4f, 4f, 20f, 20f, 22f, 136f, false, stroke)
                    line(20, 4, 20, 9); line(20, 9, 15, 9); line(4, 20, 4, 15); line(4, 15, 9, 15)
                }
                Symbol.ALERTS -> {
                    circle(12, 10, 1.5f); line(12, 12, 12, 21)
                    drawArc(3f, 1f, 21f, 19f, -48f, 96f, false, stroke)
                    drawArc(3f, 1f, 21f, 19f, 132f, 96f, false, stroke)
                    drawArc(7f, 5f, 17f, 15f, -45f, 90f, false, stroke)
                    drawArc(7f, 5f, 17f, 15f, 135f, 90f, false, stroke)
                }
                Symbol.STORAGE -> { rect(2, 12, 22, 20); line(2, 14, 6, 4); line(6, 4, 18, 4); line(18, 4, 22, 14); line(6, 16, 7, 16) }
                Symbol.ABOUT -> { circle(12, 12, 9f); line(12, 11, 12, 16); line(12, 7, 12, 7) }
            }
            restoreToCount(checkpoint)
        }
    }

    fun icon(id: Int, label: String, tap: () -> Unit) =
        ImageButton(controlContext, null, android.R.attr.borderlessButtonStyle).apply {
            val symbol = when (id) {
                android.R.drawable.ic_menu_revert -> Symbol.BACK
                android.R.drawable.ic_input_add -> Symbol.ADD
                android.R.drawable.ic_menu_preferences -> Symbol.SETTINGS
                android.R.drawable.ic_menu_agenda -> Symbol.SERVERS
                android.R.drawable.ic_menu_more -> Symbol.MORE
                android.R.drawable.ic_menu_close_clear_cancel -> Symbol.CLOSE
                else -> null
            }
            if (symbol != null) setImageDrawable(glyph(symbol)) else setImageResource(id)
            imageTintList = ColorStateList.valueOf(ink)
            contentDescription = label
            tooltipText = label
            background = actionable(Color.TRANSPARENT, 8)
            layoutParams = LinearLayout.LayoutParams(dp(48), dp(48))
            setPadding(dp(12), dp(12), dp(12), dp(12))
            setOnClickListener { tap() }
        }

    /** One focus stop for a title, its current value/summary, and the disclosure affordance. */
    fun entry(title: String, summary: String, tap: () -> Unit) = entry(title, summary, false, tap)

    fun entry(title: String, summary: String, unread: Boolean, tap: () -> Unit): View =
        entryRow(title, summary, unread, null, tap)

    fun categoryEntry(group: SettingsGroup, summary: String, tap: () -> Unit): View {
        val symbol = when (group) {
            SettingsGroup.APPEARANCE -> Symbol.APPEARANCE
            SettingsGroup.CONNECTION -> Symbol.NETWORK
            SettingsGroup.WORKSPACE -> Symbol.WINDOWS
            SettingsGroup.SYNC -> Symbol.SYNC
            SettingsGroup.NOTIFICATIONS -> Symbol.ALERTS
            SettingsGroup.STORAGE -> Symbol.STORAGE
            SettingsGroup.ABOUT -> Symbol.ABOUT
        }
        return entryRow(t(group.zh, group.en), summary, false, symbol, tap)
    }

    private fun entryRow(title: String, summary: String, unread: Boolean, symbol: Symbol?, tap: () -> Unit): View = row().apply {
        minimumHeight = dp(56)
        setPaddingRelative(dp(12), dp(9), dp(10), dp(9))
        background = actionable(surface, 11)
        if (symbol != null) {
            val icon = ImageView(controlContext).apply {
                importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
                background = shape(tint, 8)
                setImageDrawable(glyph(symbol, 20, accent))
                scaleType = ImageView.ScaleType.CENTER
            }
            addView(icon, LinearLayout.LayoutParams(dp(32), dp(32)).apply { marginEnd = dp(12) })
        }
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

    fun searchField(parent: LinearLayout, label: String, input: EditText) {
        if (input.id == View.NO_ID) input.id = View.generateViewId()
        parent.addView(text(label, 14, true).apply { labelFor = input.id })
        gap(parent, 4)
        val bar = row().apply { background = shape(surface, 9, line) }
        val clear = icon(android.R.drawable.ic_menu_close_clear_cancel, t("清空搜索", "Clear search")) {
            input.requestFocus()
            input.text.clear()
        }
        input.apply {
            imeOptions = imeOptions or android.view.inputmethod.EditorInfo.IME_ACTION_SEARCH
            val icon = glyph(Symbol.SEARCH, 20, quiet)
            setCompoundDrawablesRelativeWithIntrinsicBounds(icon, null, null, null)
            compoundDrawablePadding = dp(8)
            background = StateListDrawable().apply {
                addState(intArrayOf(android.R.attr.state_focused), shape(surface, 9, accent, 2))
                addState(intArrayOf(), shape(Color.TRANSPARENT, 9))
            }
            setOnEditorActionListener { _, action, _ ->
                if (action != android.view.inputmethod.EditorInfo.IME_ACTION_SEARCH) false
                else {
                    a.getSystemService(android.view.inputmethod.InputMethodManager::class.java)
                        ?.hideSoftInputFromWindow(windowToken, 0)
                    true
                }
            }
            fun showClear() { clear.visibility = if (text.isNullOrEmpty()) View.GONE else View.VISIBLE }
            showClear()
            addTextChangedListener(object : android.text.TextWatcher {
                override fun beforeTextChanged(s: CharSequence?, start: Int, count: Int, after: Int) = Unit
                override fun onTextChanged(s: CharSequence?, start: Int, before: Int, count: Int) = showClear()
                override fun afterTextChanged(s: android.text.Editable?) = Unit
            })
        }
        stretch(input)
        bar.addView(input)
        bar.addView(clear)
        parent.addView(bar)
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
