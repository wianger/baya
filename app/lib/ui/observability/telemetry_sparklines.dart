import 'package:app/ui/core/themes/themes.dart';
import 'package:flutter/material.dart';

/// Compact 10-minute trend sparklines for CPU%, RAM%, and RTT (ms).
class TelemetrySparklines extends StatelessWidget {
  const TelemetrySparklines({required this.points, super.key});

  final List<Map<String, dynamic>> points;

  @override
  Widget build(BuildContext context) {
    final colors = context.colors;
    final cpu = points
        .map((p) => ((p['cpuPct'] as num?)?.toDouble() ?? 0).clamp(0.0, 100.0))
        .toList(growable: false);
    final mem = points
        .map((p) => ((p['memPct'] as num?)?.toDouble() ?? 0).clamp(0.0, 100.0))
        .toList(growable: false);
    final rttRaw = points
        .map((p) => (p['rttMs'] as num?)?.toDouble())
        .whereType<double>()
        .toList(growable: false);

    return Padding(
      padding: const EdgeInsets.fromLTRB(16, 10, 16, 14),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Row(
            children: [
              _LegendDot(
                color: colors.accent,
                label: 'CPU ${cpu.last.round()}%',
              ),
              const SizedBox(width: 12),
              _LegendDot(color: colors.text, label: 'RAM ${mem.last.round()}%'),
              if (rttRaw.isNotEmpty) ...[
                const SizedBox(width: 12),
                _LegendDot(
                  color: colors.success,
                  label: 'RTT ${rttRaw.last.round()}ms',
                ),
              ],
            ],
          ),
          const SizedBox(height: 8),
          SizedBox(
            height: 44,
            width: double.infinity,
            child: CustomPaint(
              painter: _SparklinePainter(
                cpu: cpu,
                mem: mem,
                rtt: rttRaw,
                cpuColor: colors.accent,
                memColor: colors.text.withValues(alpha: 0.65),
                rttColor: colors.success,
                gridColor: colors.border,
              ),
            ),
          ),
        ],
      ),
    );
  }
}

class _LegendDot extends StatelessWidget {
  const _LegendDot({required this.color, required this.label});

  final Color color;
  final String label;

  @override
  Widget build(BuildContext context) {
    return Row(
      mainAxisSize: MainAxisSize.min,
      children: [
        Container(
          width: 7,
          height: 7,
          decoration: BoxDecoration(color: color, shape: BoxShape.circle),
        ),
        const SizedBox(width: 5),
        Text(
          label,
          style: context.typo.mono.copyWith(
            fontSize: BayaType.caption,
            color: context.colors.muted,
          ),
        ),
      ],
    );
  }
}

class _SparklinePainter extends CustomPainter {
  const _SparklinePainter({
    required this.cpu,
    required this.mem,
    required this.rtt,
    required this.cpuColor,
    required this.memColor,
    required this.rttColor,
    required this.gridColor,
  });

  final List<double> cpu;
  final List<double> mem;
  final List<double> rtt;
  final Color cpuColor;
  final Color memColor;
  final Color rttColor;
  final Color gridColor;

  @override
  void paint(Canvas canvas, Size size) {
    if (size.width <= 0 || size.height <= 0) return;
    final gridPaint = Paint()
      ..color = gridColor
      ..strokeWidth = 0.75;
    canvas.drawLine(
      Offset(0, size.height * 0.5),
      Offset(size.width, size.height * 0.5),
      gridPaint,
    );
    canvas.drawLine(
      Offset(0, size.height - 0.5),
      Offset(size.width, size.height - 0.5),
      gridPaint,
    );

    _drawSeries(canvas, size, mem, 100.0, memColor, 1.4, fill: false);
    _drawSeries(canvas, size, cpu, 100.0, cpuColor, 1.8, fill: true);
    if (rtt.length >= 2) {
      var maxRtt = 50.0;
      for (final v in rtt) {
        if (v > maxRtt) maxRtt = v;
      }
      _drawSeries(canvas, size, rtt, maxRtt, rttColor, 1.3, fill: false);
    }
  }

  void _drawSeries(
    Canvas canvas,
    Size size,
    List<double> values,
    double maxVal,
    Color color,
    double width, {
    required bool fill,
  }) {
    if (values.length < 2) return;
    final path = Path();
    final stepX = size.width / (values.length - 1);
    for (var i = 0; i < values.length; i++) {
      final x = i * stepX;
      final norm = (values[i] / maxVal).clamp(0.0, 1.0);
      final y = size.height - norm * (size.height - 4) - 2;
      if (i == 0) {
        path.moveTo(x, y);
      } else {
        path.lineTo(x, y);
      }
    }
    if (fill) {
      final fillPath = Path.from(path)
        ..lineTo(size.width, size.height)
        ..lineTo(0, size.height)
        ..close();
      canvas.drawPath(
        fillPath,
        Paint()
          ..color = color.withValues(alpha: 0.14)
          ..style = PaintingStyle.fill,
      );
    }
    canvas.drawPath(
      path,
      Paint()
        ..color = color
        ..style = PaintingStyle.stroke
        ..strokeWidth = width
        ..strokeCap = StrokeCap.round
        ..strokeJoin = StrokeJoin.round,
    );
  }

  @override
  bool shouldRepaint(_SparklinePainter oldDelegate) =>
      oldDelegate.cpu != cpu ||
      oldDelegate.mem != mem ||
      oldDelegate.rtt != rtt;
}
