#!/bin/sh
# Замена команд node и npm в образе CRM: сама CRM в Node не нуждается (docs/dev/rust-port.md, «Образ и служебные команды
# без Node»). В образе с коннектором Telegram настоящий Node лежит в стороне и достаётся только коннектору. Старые вызовы остались на чужих серверах: обновлятор прежних версий делает копию через
# `node scripts/backup.mjs create`, у администраторов такие же строки в cron. Прежний обновлятор сам себя не обновляет,
# поэтому без этой прослойки обновление остановилось бы на копии базы, а откат не вернул бы базу.
crm=today-crm-server
real=/usr/local/lib/today-crm/node

name=$(basename "$0")
if [ "$name" = npm ]; then
  [ "$1" = run ] && shift
  script=$1
  [ $# -gt 0 ] && shift
  [ "$1" = -- ] && shift
  case $script in
    start) exec $crm ;;
    backup) exec $crm backup create "$@" ;;
    backup:verify) exec $crm backup verify "$@" ;;
    backup:restore) exec $crm backup restore "$@" ;;
  esac
  echo "В образе CRM нет npm. Список команд: $crm help" >&2
  exit 1
fi

# коннектор Telegram и его проверка здоровья (node -e …) из compose.telegram.yaml
if [ -x $real ]; then
  case $1 in
    -e | connectors/telegram/* | ./connectors/telegram/* | /app/connectors/telegram/*) exec $real "$@" ;;
  esac
fi

# ключи самого Node (--env-file-if-exists=.env, --max-old-space-size=…) программе не нужны
while :; do
  case $1 in
    --*=*) shift ;;
    *) break ;;
  esac
done
script=${1#./}
script=${script#/app/}
[ $# -gt 0 ] && shift
case $script in
  server/index.js) exec $crm ;;
  scripts/backup.mjs) exec $crm backup "$@" ;;
  scripts/contact-phones.mjs) exec $crm contact-phones "$@" ;;
  scripts/split-contact-names.mjs) exec $crm split-contact-names "$@" ;;
  scripts/clear-telegram-dialogs.mjs) exec $crm clear-telegram-dialogs "$@" ;;
  scripts/cloud-account.mjs) exec $crm cloud-account "$@" ;;
  connectors/telegram/*)
    echo "Этот образ CRM собран без коннектора Telegram. Соберите его с целью bundle: docs/admin/telegram.md." >&2
    exit 1
    ;;
esac
echo "В образе CRM нет Node.js. Список команд: $crm help" >&2
exit 1
