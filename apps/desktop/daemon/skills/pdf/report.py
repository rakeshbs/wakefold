"""Editable example. Run python3 report.py in the workspace."""
from pathlib import Path

from reportlab.lib.styles import getSampleStyleSheet
from reportlab.platypus import Paragraph, SimpleDocTemplate

styles = getSampleStyleSheet()
output = Path(__file__).with_name("report.pdf")
document = SimpleDocTemplate(str(output), title="Report")
document.build([
    Paragraph("Report", styles["Title"]),
    Paragraph("Replace this paragraph with the requested content.", styles["BodyText"]),
])
