import 'dart:math' as math;

import 'package:flutter/material.dart';

/// Where "0 dB" sits on a fader throw (a touch above centre, like the hardware).
const double kUnityGain = 0.78;

/// Model-12-inspired console palette. Deliberately dark in both themes — the
/// console reads as a piece of hardware sitting on the desk, not a themed pane.
class Console {
  static const panel = Color(0xFF17191C);
  static const panelHi = Color(0xFF212429);
  static const strip = Color(0xFF24272B);
  static const stripEdge = Color(0xFF0E0F11);
  static const slot = Color(0xFF0C0D0F);
  static const capGrey = Color(0xFF42464C);
  static const capGreyHi = Color(0xFF60656C);
  static const capLight = Color(0xFFE4E7EA); // near-white fader cap, like the unit
  static const screenprint = Color(0xFF8A9199);

  // Knob / button accents taken from the device.
  static const eq = Color(0xFF4FA3D1); // blue EQ
  static const comp = Color(0xFF66BB6A); // green COMP
  static const aux = Color(0xFFE0863C); // orange AUX
  static const pan = Color(0xFFBCC2C9); // light PAN
  static const soloLed = Color(0xFF5BD35B); // green SOLO
  static const muteLed = Color(0xFFE0A82E); // amber MUTE

  // Master section caps.
  static const gold = Color(0xFFC9A227); // FX
  static const white = Color(0xFFE6E6E6); // SUB
  static const red = Color(0xFFC0392B); // MAIN

  // Brushed-gold master panel (the real unit's MAIN-fader section is a brushed
  // gold plate). A top→bottom plate: bright specular edge → warm base → shadow.
  static const goldHi = Color(0xFFEFD37F); // top specular highlight
  static const goldPlate = Color(0xFFCBA331); // warm brushed base
  static const goldShadow = Color(0xFF8A6E18); // lower shadow
  static const goldInk = Color(0xFF3A2D07); // dark screenprint on gold
  static const goldTopEdge = Color(0xFFF6E6AE); // bright top border (gold)
  static const goldLitLip = Color(0x22F6E6AE); // warm lit lip in the LCD well

  // Brushed-steel variant of the master plate, for the OP-1 Field skin: the
  // same specular→base→shadow plate and lit lip, cooled to a neutral steel.
  static const steelHi = Color(0xFFEDEFF1); // top specular highlight
  static const steelPlate = Color(0xFFBFC4C8); // cool brushed base
  static const steelShadow = Color(0xFF828991); // lower shadow
  static const steelInk = Color(0xFF2B3036); // dark screenprint on steel
  static const steelTopEdge = Color(0xFFF4F6F8); // bright top border (steel)
  static const steelLitLip = Color(0x22EAF0F5); // cool lit lip in the LCD well

  // Gloss-black LCD surround.
  static const glossBlack = Color(0xFF0A0C0E);
  // Matte dark inset panel (non-glossy) for the LIMITER/LOUDNESS section.
  static const matteDark = Color(0xFF1B1D21);
}

/// The console's per-device skin, provided above the console tree so leaf
/// widgets (strips, labels, controls) can adapt without threading parameters.
///
/// The Tascam console is dark hardware (the [Console] palette). The OP-1 Field
/// gets a light *surface* treatment — pale background, off-white strips, dark
/// ink labels — while the colourful knobs, LEDs and the master section keep
/// their accents. The custom-painted controls also read [isOp1] to switch to
/// their OP-1-style rendering.
class ConsoleSkin extends InheritedWidget {
  const ConsoleSkin({super.key, required this.isOp1, required super.child});

  /// True when the connected device is an OP-1 Field (`theme_id == 'op1f'`).
  final bool isOp1;

  // OP-1 Field light surface palette — cool silver / neutral white (the Field's
  // aluminium body reads cool, not creamy).
  static const _op1Panel = Color(0xFFE2E4E5);
  static const _op1PanelHi = Color(0xFFEDEEEF);
  static const _op1Strip = Color(0xFFF3F4F5);
  static const _op1StripEdge = Color(0xFFC8CACC);
  static const _op1Ink = Color(0xFF26282B);

  /// The console background / main panel.
  Color get panel => isOp1 ? _op1Panel : Console.panel;

  /// A slightly raised panel (headers, insets).
  Color get panelHi => isOp1 ? _op1PanelHi : Console.panelHi;

  /// A channel strip's surface.
  Color get strip => isOp1 ? _op1Strip : Console.strip;

  /// A channel strip's border / the dividers between sections.
  Color get stripEdge => isOp1 ? _op1StripEdge : Console.stripEdge;

  /// Screen-printed label / foreground text colour.
  Color get ink => isOp1 ? _op1Ink : Console.screenprint;

  static const ConsoleSkin _fallback =
      ConsoleSkin(isOp1: false, child: SizedBox.shrink());

  /// The nearest skin, or a dark (Tascam) fallback when none is in scope.
  static ConsoleSkin of(BuildContext context) =>
      context.dependOnInheritedWidgetOfExactType<ConsoleSkin>() ?? _fallback;

  @override
  bool updateShouldNotify(ConsoleSkin old) => isOp1 != old.isOp1;
}

/// Small letter-spaced screenprint label, as silk-screened on the panel.
class ScreenLabel extends StatelessWidget {
  const ScreenLabel(this.text, {super.key, this.color, this.size = 9});
  final String text;
  final Color? color;
  final double size;

  @override
  Widget build(BuildContext context) {
    return Text(
      text,
      textAlign: TextAlign.center,
      style: TextStyle(
        color: color ?? ConsoleSkin.of(context).ink,
        fontSize: size,
        height: 1.0,
        fontWeight: FontWeight.w700,
        letterSpacing: 0.8,
      ),
    );
  }
}

/// A vertical hardware fader. Drag (or click a spot) to set 0..1; double-click
/// snaps to unity. Empty/disabled strips render greyed with the cap parked low.
class FaderSlider extends StatelessWidget {
  const FaderSlider({
    super.key,
    required this.value,
    required this.onChanged,
    this.enabled = true,
    this.capColor,
    this.width = 42,
  });

  final double value; // 0..1
  final ValueChanged<double>? onChanged;
  final bool enabled;
  final Color? capColor;
  final double width;

  static const double _capH = 51.4; // centre groove 30% longer than before
  static const double _edgeH = 9.68; // fixed top/bottom bands; growth is in the centre
  static const double _pad = 10;

  @override
  Widget build(BuildContext context) {
    return LayoutBuilder(
      builder: (context, c) {
        final h = c.maxHeight;
        final travel = h - _capH - 2 * _pad;
        void handle(double dy) {
          if (!enabled || onChanged == null) return;
          final top = _pad + _capH / 2;
          final v = 1 - ((dy - top) / travel);
          onChanged!(v.clamp(0.0, 1.0));
        }

        return GestureDetector(
          behavior: HitTestBehavior.opaque,
          onPanStart: (d) => handle(d.localPosition.dy),
          onPanUpdate: (d) => handle(d.localPosition.dy),
          onDoubleTap:
              enabled ? () => onChanged?.call(kUnityGain) : null,
          child: MouseRegion(
            cursor: enabled
                ? SystemMouseCursors.resizeUpDown
                : SystemMouseCursors.basic,
            child: Builder(
              builder: (context) {
                final op1 = ConsoleSkin.of(context).isOp1;
                return CustomPaint(
                  size: Size(width, h),
                  painter: _FaderPainter(
                    value: value,
                    enabled: enabled,
                    // OP-1 cap is a soft mid-grey plastic blob (a near-white cap
                    // would wash out on the light strip); Tascam keeps its pale
                    // metal cap.
                    capColor: capColor ??
                        (op1 ? const Color(0xFF8C8F94) : Console.capLight),
                    op1: op1,
                  ),
                );
              },
            ),
          ),
        );
      },
    );
  }
}

class _FaderPainter extends CustomPainter {
  _FaderPainter({
    required this.value,
    required this.enabled,
    required this.capColor,
    this.op1 = false,
  });

  final double value;
  final bool enabled;
  final Color capColor;

  /// OP-1 Field styling: a smooth plastic-blob cap (no grip ridges or seams).
  final bool op1;

  @override
  void paint(Canvas canvas, Size size) {
    final cx = size.width / 2;
    const pad = FaderSlider._pad;
    const capH = FaderSlider._capH;
    final travel = size.height - capH - 2 * pad;
    final topCentre = pad + capH / 2;
    final capCentreY = topCentre + (1 - value) * travel;

    // Recessed slot.
    final slotRect = RRect.fromRectAndRadius(
      Rect.fromLTWH(cx - 3, pad, 6, size.height - 2 * pad),
      const Radius.circular(3),
    );
    canvas.drawRRect(
      slotRect,
      Paint()..color = op1 ? const Color(0xFFD8D4CA) : Console.slot,
    );
    canvas.drawRRect(
      slotRect,
      Paint()
        ..style = PaintingStyle.stroke
        ..strokeWidth = 1
        ..color = Colors.black.withValues(alpha: 0.6),
    );

    // DB tick marks down one side.
    final tick = Paint()
      ..color = (op1 ? Colors.black : Console.screenprint)
          .withValues(alpha: enabled ? (op1 ? 0.3 : 0.35) : 0.16)
      ..strokeWidth = 1;
    for (var i = 0; i <= 10; i++) {
      final y = topCentre + travel * (i / 10);
      final long = i == 0 || i == 5 || i == 10;
      canvas.drawLine(
        Offset(cx + 6, y),
        Offset(cx + (long ? 12 : 9), y),
        tick,
      );
    }

    // OP-1 Field: a smooth plastic-blob cap — one rounded body with a soft
    // gradient and a glossy top highlight, no grip ridges or seams.
    if (op1) {
      const capW = 30.0;
      const blobH = 34.0; // shorter and rounder than the Tascam cap
      final capRect = RRect.fromRectAndRadius(
        Rect.fromCenter(
            center: Offset(cx, capCentreY), width: capW, height: blobH),
        const Radius.circular(14),
      );
      final base = enabled ? capColor : capColor.withValues(alpha: 0.4);
      // Drop shadow.
      canvas.drawRRect(
        capRect.shift(const Offset(0, 2.5)),
        Paint()..color = Colors.black.withValues(alpha: 0.25),
      );
      // Smooth body gradient (glossy plastic).
      canvas.drawRRect(
        capRect,
        Paint()
          ..shader = LinearGradient(
            begin: Alignment.topCenter,
            end: Alignment.bottomCenter,
            colors: [
              Color.lerp(base, Colors.white, 0.5)!,
              base,
              Color.lerp(base, Colors.black, 0.22)!,
            ],
            stops: const [0.0, 0.5, 1.0],
          ).createShader(capRect.outerRect),
      );
      // Glossy highlight near the top.
      final glossRect = RRect.fromRectAndRadius(
        Rect.fromCenter(
          center: Offset(cx, capCentreY - blobH * 0.26),
          width: capW * 0.58,
          height: blobH * 0.26,
        ),
        const Radius.circular(8),
      );
      canvas.drawRRect(
        glossRect,
        Paint()..color = Colors.white.withValues(alpha: enabled ? 0.5 : 0.2),
      );
      // Outer border.
      canvas.drawRRect(
        capRect,
        Paint()
          ..style = PaintingStyle.stroke
          ..strokeWidth = 1
          ..color = Colors.black.withValues(alpha: 0.35),
      );
      // Value indicator groove across the middle.
      canvas.drawLine(
        Offset(cx - capW / 2 + 5, capCentreY),
        Offset(cx + capW / 2 - 5, capCentreY),
        Paint()
          ..color = Colors.black.withValues(alpha: enabled ? 0.5 : 0.25)
          ..strokeWidth = 1.5
          ..strokeCap = StrokeCap.round,
      );
      return;
    }

    // The cap — a fader handle in three vertical sections: a light top edge, a
    // recessed centre (dark at the top fading to light at the bottom), and a
    // darker bottom edge.
    const capW = 26.0;
    final capRect = RRect.fromRectAndRadius(
      Rect.fromCenter(
          center: Offset(cx, capCentreY), width: capW, height: capH),
      const Radius.circular(5),
    );
    final base = enabled ? capColor : Console.capGrey.withValues(alpha: 0.4);
    final capTop = capCentreY - capH / 2;
    final capBottom = capCentreY + capH / 2;
    final left = cx - capW / 2;
    const edgeH = FaderSlider._edgeH;

    // Drop shadow.
    canvas.drawRRect(
      capRect.shift(const Offset(0, 2.5)),
      Paint()..color = Colors.black.withValues(alpha: 0.5),
    );

    canvas.save();
    canvas.clipRRect(capRect);
    // Top edge — light.
    canvas.drawRect(
      Rect.fromLTWH(left, capTop, capW, edgeH),
      Paint()..color = Color.lerp(base, Colors.white, 0.45)!,
    );
    // Centre section — recessed: dark at the top, light at the bottom.
    final centre = Rect.fromLTRB(left, capTop + edgeH, left + capW, capBottom - edgeH);
    canvas.drawRect(
      centre,
      Paint()
        ..shader = LinearGradient(
          begin: Alignment.topCenter,
          end: Alignment.bottomCenter,
          colors: [
            Color.lerp(base, Colors.black, 0.28)!,
            Color.lerp(base, Colors.white, 0.32)!,
          ],
        ).createShader(centre),
    );
    // Horizontal grip ridges across the centre section (embossed: a dark groove
    // with a light edge just below), skipping a clear band at the indicator.
    final ridgeDark = Paint()
      ..color = Colors.black.withValues(alpha: enabled ? 0.18 : 0.08)
      ..strokeWidth = 1;
    final ridgeLite = Paint()
      ..color = Colors.white.withValues(alpha: enabled ? 0.45 : 0.18)
      ..strokeWidth = 1;
    for (var y = capTop + edgeH + 2.5;
        y < capBottom - edgeH - 1.5;
        y += 4.0) {
      if ((y - capCentreY).abs() < 3) continue; // leave room for the pointer
      canvas.drawLine(Offset(left + 2, y), Offset(left + capW - 2, y), ridgeDark);
      canvas.drawLine(
          Offset(left + 2, y + 1), Offset(left + capW - 2, y + 1), ridgeLite);
    }
    // Bottom edge — darker.
    canvas.drawRect(
      Rect.fromLTWH(left, capBottom - edgeH, capW, edgeH),
      Paint()..color = Color.lerp(base, Colors.black, 0.32)!,
    );
    // Seam shadows where the sections meet.
    final seam = Paint()
      ..color = Colors.black.withValues(alpha: 0.4)
      ..strokeWidth = 1;
    canvas.drawLine(Offset(left, capTop + edgeH),
        Offset(left + capW, capTop + edgeH), seam);
    canvas.drawLine(Offset(left, capBottom - edgeH),
        Offset(left + capW, capBottom - edgeH), seam);
    canvas.restore();

    // Outer border.
    canvas.drawRRect(
      capRect,
      Paint()
        ..style = PaintingStyle.stroke
        ..strokeWidth = 1
        ..color = Colors.black.withValues(alpha: 0.6),
    );
    // Crisp highlight along the top edge.
    canvas.drawLine(
      Offset(left + 3, capTop + 1.5),
      Offset(left + capW - 3, capTop + 1.5),
      Paint()
        ..color = Colors.white.withValues(alpha: enabled ? 0.5 : 0.2)
        ..strokeWidth = 1,
    );
    // Bold black centre indicator line (reads the value), with a light edge
    // just below so it reads as a recessed groove on the pale cap.
    canvas.drawLine(
      Offset(left + 2, capCentreY + 1.5),
      Offset(left + capW - 2, capCentreY + 1.5),
      Paint()
        ..color = Colors.white.withValues(alpha: enabled ? 0.55 : 0.2)
        ..strokeWidth = 1,
    );
    canvas.drawLine(
      Offset(left + 2, capCentreY),
      Offset(left + capW - 2, capCentreY),
      Paint()
        ..color = enabled
            ? Colors.black.withValues(alpha: 0.85)
            : Colors.black.withValues(alpha: 0.35)
        ..strokeWidth = 2,
    );
  }

  @override
  bool shouldRepaint(_FaderPainter old) =>
      old.value != value ||
      old.enabled != enabled ||
      old.capColor != capColor ||
      old.op1 != op1;
}

/// A rotary knob. Drag up/down to turn. `bipolar` centres the detent (pan, EQ);
/// otherwise it sweeps 0..1 from the lower-left (sends, comp). Double-click
/// returns to the detent / zero.
class RotaryKnob extends StatefulWidget {
  const RotaryKnob({
    super.key,
    required this.value,
    required this.onChanged,
    this.bipolar = false,
    this.size = 30,
    this.color,
    this.enabled = true,
    this.onChangeStart,
    this.onChangeEnd,
  });

  final double value; // bipolar: -1..1, else 0..1
  final ValueChanged<double>? onChanged;
  final bool bipolar;
  final double size;
  final Color? color;
  final bool enabled;

  /// Fired when the user grabs / releases the knob (pointer down / up), for
  /// transient behaviour like soloing the track while it's being adjusted.
  final VoidCallback? onChangeStart;
  final VoidCallback? onChangeEnd;

  @override
  State<RotaryKnob> createState() => _RotaryKnobState();
}

class _RotaryKnobState extends State<RotaryKnob> {
  @override
  Widget build(BuildContext context) {
    return GestureDetector(
      behavior: HitTestBehavior.opaque,
      onPanDown: (_) {
        if (!widget.enabled || widget.onChanged == null) return;
        widget.onChangeStart?.call();
      },
      onPanUpdate: (d) {
        if (!widget.enabled || widget.onChanged == null) return;
        final range = widget.bipolar ? 2.0 : 1.0;
        final lo = widget.bipolar ? -1.0 : 0.0;
        final next =
            (widget.value - d.delta.dy / 150 * range).clamp(lo, 1.0);
        widget.onChanged!(next);
      },
      onPanEnd: (_) => widget.onChangeEnd?.call(),
      onPanCancel: () => widget.onChangeEnd?.call(),
      onDoubleTap:
          widget.enabled ? () => widget.onChanged?.call(0.0) : null,
      child: MouseRegion(
        cursor: widget.enabled
            ? SystemMouseCursors.resizeUpDown
            : SystemMouseCursors.basic,
        child: Builder(
          builder: (context) {
            final op1 = ConsoleSkin.of(context).isOp1;
            // OP-1 encoders read a touch chunkier than the Tascam knobs.
            final sz = widget.size + (op1 ? 4 : 0);
            return CustomPaint(
              size: Size.square(sz),
              painter: _KnobPainter(
                value: widget.value,
                bipolar: widget.bipolar,
                enabled: widget.enabled,
                color: widget.color ?? Console.pan,
                op1: op1,
              ),
            );
          },
        ),
      ),
    );
  }
}

class _KnobPainter extends CustomPainter {
  _KnobPainter({
    required this.value,
    required this.bipolar,
    required this.enabled,
    required this.color,
    this.op1 = false,
  });

  final double value;
  final bool bipolar;
  final bool enabled;
  final Color color;

  /// OP-1 Field styling: a coloured core inside a thick white collar and a thin
  /// dark outer ring, instead of the Tascam moulded-plastic knob.
  final bool op1;

  static const double _sweep = 135 * math.pi / 180; // ±135°

  @override
  void paint(Canvas canvas, Size size) {
    final c = size.center(Offset.zero);
    final r = size.width / 2;
    final base = enabled ? color : color.withValues(alpha: 0.4);

    if (op1) {
      _paintOp1(canvas, c, r, base);
      return;
    }

    // Soft drop shadow for a little depth.
    canvas.drawCircle(
      c.translate(0, 1.5),
      r,
      Paint()..color = Colors.black.withValues(alpha: 0.35),
    );

    // Coloured face with a very subtle top-to-bottom gradient (lighter on top).
    final faceR = r - 1;
    canvas.drawCircle(
      c,
      faceR,
      Paint()
        ..shader = LinearGradient(
          begin: Alignment.topCenter,
          end: Alignment.bottomCenter,
          colors: [
            Color.lerp(base, Colors.white, 0.16)!,
            base,
            Color.lerp(base, Colors.black, 0.16)!,
          ],
          stops: const [0.0, 0.5, 1.0],
        ).createShader(Rect.fromCircle(center: c, radius: faceR)),
    );

    // Crisp dark edge for definition against the strip.
    canvas.drawCircle(
      c,
      faceR,
      Paint()
        ..style = PaintingStyle.stroke
        ..strokeWidth = 1
        ..color = Colors.black.withValues(alpha: 0.55),
    );

    // Crisp highlight catching the light on the top edge.
    const top = 3 * math.pi / 2;
    canvas.drawArc(
      Rect.fromCircle(center: c, radius: faceR - 1),
      top - 0.95,
      1.9,
      false,
      Paint()
        ..style = PaintingStyle.stroke
        ..strokeWidth = 1.6
        ..strokeCap = StrokeCap.round
        ..color = Colors.white.withValues(alpha: enabled ? 0.8 : 0.4),
    );

    // Selector line — always black.
    final frac = bipolar ? (value + 1) / 2 : value;
    final angle = -math.pi / 2 + (frac * 2 - 1) * _sweep;
    final dir = Offset(math.cos(angle), math.sin(angle));
    canvas.drawLine(
      c + dir * 2,
      c + dir * (r - 3),
      Paint()
        ..color = Colors.black.withValues(alpha: enabled ? 0.88 : 0.4)
        ..strokeWidth = 2.5
        ..strokeCap = StrokeCap.round,
    );
  }

  /// OP-1 Field encoder: a coloured core, a thick white collar, and a thin dark
  /// outer ring. Proportions scale to the knob's footprint (the strip knobs are
  /// only ~28px), echoing the device's chunky white-ringed encoders. Tweak
  /// [_collarFrac] / the ring widths to taste.
  void _paintOp1(Canvas canvas, Offset c, double r, Color base) {
    const collarFrac = 0.3; // white collar width as a fraction of the radius
    final outerR = r - 0.75; // thin dark outer circle, just inside the footprint
    final collarOuter = outerR - 1.5; // small gap between the dark ring & collar
    final collarW = (r * collarFrac).clamp(3.0, 7.0); // ~6px on a 30px knob
    final coreR = (collarOuter - collarW).clamp(2.0, r);

    // Soft drop shadow.
    canvas.drawCircle(
      c.translate(0, 1),
      outerR,
      Paint()..color = Colors.black.withValues(alpha: 0.28),
    );

    // White collar: a white disc, with the coloured core laid on top.
    canvas.drawCircle(
      c,
      collarOuter,
      Paint()..color = enabled ? Colors.white : const Color(0xFFECEAE5),
    );

    // Coloured core with a subtle top-light gradient.
    canvas.drawCircle(
      c,
      coreR,
      Paint()
        ..shader = LinearGradient(
          begin: Alignment.topCenter,
          end: Alignment.bottomCenter,
          colors: [
            Color.lerp(base, Colors.white, 0.18)!,
            base,
            Color.lerp(base, Colors.black, 0.14)!,
          ],
          stops: const [0.0, 0.55, 1.0],
        ).createShader(Rect.fromCircle(center: c, radius: coreR)),
    );
    // Hairline between core and collar for definition.
    canvas.drawCircle(
      c,
      coreR,
      Paint()
        ..style = PaintingStyle.stroke
        ..strokeWidth = 1
        ..color = Colors.black.withValues(alpha: 0.18),
    );

    // Thin, soft outer ring (lighter than a hard black line).
    canvas.drawCircle(
      c,
      outerR,
      Paint()
        ..style = PaintingStyle.stroke
        ..strokeWidth = 1.1
        ..color = Colors.black.withValues(alpha: enabled ? 0.3 : 0.16),
    );

    // Selector line — a dark notch across the coloured core.
    final frac = bipolar ? (value + 1) / 2 : value;
    final angle = -math.pi / 2 + (frac * 2 - 1) * _sweep;
    final dir = Offset(math.cos(angle), math.sin(angle));
    canvas.drawLine(
      c + dir * (coreR * 0.25),
      c + dir * (coreR - 1.5),
      Paint()
        ..color = Colors.black.withValues(alpha: enabled ? 0.85 : 0.4)
        ..strokeWidth = 2
        ..strokeCap = StrokeCap.round,
    );
  }

  @override
  bool shouldRepaint(_KnobPainter old) =>
      old.value != value ||
      old.enabled != enabled ||
      old.color != color ||
      old.op1 != op1;
}

/// A small lit console button (MUTE / SOLO). Fills with [color] + a glow when
/// active, otherwise reads as a dark recessed key.
class ConsoleButton extends StatelessWidget {
  const ConsoleButton({
    super.key,
    required this.label,
    required this.active,
    required this.color,
    this.onTap,
    this.enabled = true,
    this.width = 30,
    this.height = 18,
    this.fontSize = 9,
    this.light = false,
  });

  final String label;
  final bool active;
  final Color color;
  final VoidCallback? onTap;
  final bool enabled;
  final double width;
  final double height;
  final double fontSize;

  /// When idle, render as a light-grey cap with black text (instead of the
  /// default light-on-dark slot). Used for the compact M/S buttons.
  final bool light;

  // Idle face for the [light] variant: a pale grey button cap.
  static const _lightFace = Color(0xFFC2C7CE);

  @override
  Widget build(BuildContext context) {
    if (ConsoleSkin.of(context).isOp1) return _buildOp1(context);

    final on = active && enabled;
    final Color idleFace = light ? _lightFace : Console.slot;
    final Color idleText = light
        ? Colors.black.withValues(alpha: enabled ? 0.78 : 0.3)
        : (enabled ? Console.screenprint : Console.screenprint.withValues(alpha: 0.4));
    final Color idleBorder = light
        ? Colors.black.withValues(alpha: 0.28)
        : Colors.black.withValues(alpha: 0.6);
    return MouseRegion(
      cursor: enabled ? SystemMouseCursors.click : SystemMouseCursors.basic,
      child: GestureDetector(
        onTap: enabled ? onTap : null,
        child: Container(
          width: width,
          height: height,
          alignment: Alignment.center,
          decoration: BoxDecoration(
            color: on ? color : idleFace,
            borderRadius: BorderRadius.circular(3),
            border: Border.all(
              color: on ? Color.lerp(color, Colors.white, 0.4)! : idleBorder,
            ),
            boxShadow: on
                ? [BoxShadow(color: color.withValues(alpha: 0.6), blurRadius: 8)]
                : null,
          ),
          child: Text(
            label,
            style: TextStyle(
              fontSize: fontSize,
              fontWeight: FontWeight.w800,
              letterSpacing: 0.5,
              color: on ? Colors.black.withValues(alpha: 0.85) : idleText,
            ),
          ),
        ),
      ),
    );
  }

  /// OP-1 Field styling: a flat square "key" with a raised round swell in the
  /// middle (a stadium swell for wide keys like BYPASS). The swell is drawn
  /// behind the label in a Stack, so the text is never clipped by it. Active →
  /// the swell lights with [color] and glows.
  Widget _buildOp1(BuildContext context) {
    final skin = ConsoleSkin.of(context);
    final on = active && enabled;
    final squareish = width <= height * 1.5;
    final swellD = (math.min(width, height) - 5).clamp(10.0, height);

    final List<Color> swellGrad = on
        ? [
            Color.lerp(color, Colors.white, 0.35)!,
            color,
            Color.lerp(color, Colors.black, 0.12)!,
          ]
        : const [Color(0xFFFCFCFD), Color(0xFFECEDEF), Color(0xFFDCDEE0)];
    final Color txt = on
        ? Colors.black.withValues(alpha: 0.85)
        : Colors.black.withValues(alpha: enabled ? 0.62 : 0.3);

    BoxDecoration swellDeco(BorderRadius radius) => BoxDecoration(
          borderRadius: radius,
          gradient: LinearGradient(
            begin: Alignment.topCenter,
            end: Alignment.bottomCenter,
            colors: swellGrad,
            stops: const [0.0, 0.55, 1.0],
          ),
          border: Border.all(
            color: Colors.black.withValues(alpha: on ? 0.22 : 0.16),
          ),
          boxShadow: on
              ? [BoxShadow(color: color.withValues(alpha: 0.6), blurRadius: 8)]
              : const [
                  BoxShadow(
                    color: Color(0x33000000),
                    offset: Offset(0, 1),
                    blurRadius: 1.5,
                  ),
                ],
        );

    final Widget swell = squareish
        ? Container(
            width: swellD,
            height: swellD,
            decoration: swellDeco(BorderRadius.circular(swellD / 2)),
          )
        : Padding(
            padding: const EdgeInsets.all(3),
            child: Container(
              decoration: swellDeco(BorderRadius.circular(height / 2)),
            ),
          );

    return MouseRegion(
      cursor: enabled ? SystemMouseCursors.click : SystemMouseCursors.basic,
      child: GestureDetector(
        onTap: enabled ? onTap : null,
        child: Container(
          width: width,
          height: height,
          decoration: BoxDecoration(
            // Flat key plate that blends into the strip — only the swell reads
            // as the button, like the OP-1's keys on its body.
            color: skin.strip,
            borderRadius: BorderRadius.circular(5),
            border: Border.all(color: skin.stripEdge),
          ),
          child: Stack(
            alignment: Alignment.center,
            children: [
              if (squareish) Center(child: swell) else Positioned.fill(child: swell),
              Text(
                label,
                style: TextStyle(
                  fontSize: fontSize,
                  fontWeight: FontWeight.w800,
                  letterSpacing: 0.5,
                  color: txt,
                ),
              ),
            ],
          ),
        ),
      ),
    );
  }
}
