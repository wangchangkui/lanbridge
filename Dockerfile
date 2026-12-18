FROM python:3.13-slim

WORKDIR /app

COPY requirements.txt ./
RUN pip install --no-cache-dir -r requirements.txt

COPY app.py clipboard_watcher.py db.py launcher.py net_utils.py paths.py screenshot_tool.py tray.py upload_manager.py ./
COPY templates/ ./templates/
COPY static/ ./static/

ENV LANBRIDGE_PORT=8787
ENV LANBRIDGE_DATA_DIR=/data
VOLUME ["/data"]
EXPOSE 8787

CMD ["python", "launcher.py", "--cli", "--port", "8787"]
