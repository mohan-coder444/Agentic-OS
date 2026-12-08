FROM python:3.11-slim
WORKDIR /app
COPY services/cookbook/requirements.txt ./
RUN pip install --no-cache-dir -r requirements.txt
COPY services/cookbook/. .
EXPOSE 8004
CMD ["uvicorn", "app:app", "--host", "0.0.0.0", "--port", "8004"]
