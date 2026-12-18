# HTTPS, обратный прокси и оформление

Стандартный Compose открывает интерфейс по **HTTP**: порт хоста `19000`
(`IRONRAG_PORT`) ведет на `8080` контейнера. Это подходит, когда TLS
завершается на ingress или обратном прокси.

## TLS в контейнере nginx

Смонтируйте сертификат и ключ, опубликуйте один порт для TCP и UDP:

```yaml
services:
  frontend:
    ports:
      - "8443:8443/tcp"
      - "8443:8443/udp"
    volumes:
      - ./certs/fullchain.pem:/etc/nginx/tls/tls.crt:ro
      - ./certs/privkey.pem:/etc/nginx/tls/tls.key:ro
```

Другие пути задают `IRONRAG_NGINX_TLS_CERTIFICATE_PATH` и
`IRONRAG_NGINX_TLS_CERTIFICATE_KEY_PATH`. Если одного из файлов нет, работает
только HTTP. С обоими файлами nginx включает HTTPS и HTTP/2 на `8443/tcp`,
HTTP/3 на `8443/udp`. `Alt-Svc` сообщает порт из адреса запроса или 443,
если порт не указан. До API nginx обращается по HTTP/1.1.

## Проверка обратного прокси

Направьте запросы на `frontend`. В контейнере `IRONRAG_API_UPSTREAM` задает
адрес API для `/v1/*`. На внешнем прокси:

- Отключите буферизацию ответов (`proxy_buffering off`) для
  [событий ассистента](./PIPELINE.md#беседы-и-восстановление-ответа) и MCP
  (SSE), выгрузки графа (NDJSON) и снимков библиотеки.
- Оставьте буферизацию запросов включенной для JSON. Для загрузки архива по
  `/v1/content/libraries/{libraryId}/snapshot` задайте `proxy_request_buffering off`.
- Не повторяйте автоматически `POST` после таймаута. Для
  `POST /v1/ops/ingest-queue/jobs/{jobId}/execute` и снимков встроенный nginx
  ждет между чтениями ответа до 1800 с, для остальных `/v1/` - до 300 с.

## Название и логотип

При запуске интерфейс читает `/branding.json`. Пустой объект `{}` оставляет
название и логотип IronRAG. Пересобирать образ не нужно.

```json
{
  "displayName": "База знаний команды",
  "logoUrl": "/brand/logo.svg",
  "iconUrl": "/brand/icon.svg",
  "faviconUrl": "/brand/favicon.png"
}
```

`displayName` задает название, заголовок вкладки и Open Graph title.
Укажите от 1 до 120 символов без учета крайних пробелов. Неизвестные поля
отклоняются. HTML и CSS не поддерживаются.

`logoUrl` задает логотип. По умолчанию `iconUrl` берет значение `logoUrl`,
а `faviconUrl` - `iconUrl`. Укажите путь от корня сайта или полный HTTP(S)-адрес
с теми же протоколом, хостом и портом. Длина адреса - до 2048 символов.
Адреса с `//` вместо протокола, пробелами или учетными данными недопустимы.

Создайте `branding.json` и каталог `brand/` рядом с Compose-файлом. Добавьте
в `compose.override.yaml` тома только для чтения:

```yaml
services:
  frontend:
    volumes:
      - ./branding.json:/usr/share/nginx/html/branding.json:ro
      - ./brand:/usr/share/nginx/html/brand:ro
```

Выполните `docker compose up -d frontend` и обновите страницу. В Kubernetes
смонтируйте файл из ConfigMap по тому же пути. Конфигурация запрашивается с
`no-store`. Обновляйте ее вместе с изображениями и меняйте имена новых файлов.
Если `/branding.json` недоступен, некорректен или не загружается за пять
секунд, вместо интерфейса откроется экран ошибки. Проверьте путь в консоли
браузера, исправьте файл и обновите страницу.

Для локального Vite измените `apps/web/public/branding.json`, изображения
положите в `apps/web/public/brand/`. Не добавляйте настройки конкретной
установки в Git. Компоненты используют `getBranding().displayName` из `@/app/branding` и
`Brand` / `BrandMark` из `@/app/Brand`. `BrandMark` принимает `compact`, `size`
и `className`; это декоративное изображение, поэтому при использовании без
текста добавьте доступное название в вызывающем компоненте.
