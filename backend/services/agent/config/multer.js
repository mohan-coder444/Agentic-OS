import multer from "multer";
import path from "path";
import fs from "fs";
import { fileURLToPath } from "url";

const configDir = path.dirname(fileURLToPath(import.meta.url));
const defaultUploadDir = path.join(configDir, "temp");

function getUploadDir() {
  const configured = process.env.AGENT_UPLOAD_DIR?.trim();
  return configured ? path.resolve(configured) : defaultUploadDir;
}

function ensureUploadDir(callback) {
  const directory = getUploadDir();
  fs.mkdir(directory, { recursive: true }, (error) => {
    callback(error, error ? undefined : directory);
  });
}

const storage = multer.diskStorage({
  destination: (req, file, cb) => ensureUploadDir(cb),
  filename: (req, file, cb) => cb(null, `${Date.now()}-${file.originalname}`),
});

// Accepted MIME types keyed by file category. Anything outside this list is
// rejected at multipart parse time — saves us from having to reject later.
const ACCEPTED = {
  "application/pdf": "pdf",
  "application/vnd.openxmlformats-officedocument.presentationml.presentation": "pptx",
  "application/vnd.ms-powerpoint": "ppt", // legacy .ppt; extraction may fail but we accept the upload
};

const fileFilter = (req, file, cb) => {
  if (ACCEPTED[file.mimetype] || file.mimetype.startsWith("image/")) {
    cb(null, true);
  } else {
    const err = new Error(`Unsupported type: ${file.mimetype}. Allowed: PDF, PPTX, image.`);
    // The shared error handler passes a status+code error through unchanged,
    // so an unsupported upload is a 400 and not a 500.
    err.status = 400;
    err.code = "INVALID_INPUT";
    cb(err, false);
  }
};

export default multer({ storage, fileFilter, limits: { fileSize: 10 * 1024 * 1024 } });
export { ensureUploadDir, getUploadDir };
