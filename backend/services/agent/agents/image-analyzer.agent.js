import fs from "fs";
import path from "path";
import { getMistral } from "../config/llm.js";
import { getUploadDir } from "../config/multer.js";
import { AgentError } from "../utils/agentError.js";

// Image Analyzer agent — image-to-text (distinct from vision/image-generate)
export const imageAnalyzerAgent = async (state) => {
  const prompt = state.prompt || "";
  const fileName = state.fileName || "";
  if (!fileName) throw new AgentError("INVALID_INPUT", "No image file was provided.");
  const uploadDir = getUploadDir();
  const filePath = path.join(uploadDir, fileName);
  // Second layer behind the request schema: the resolved path must stay
  // inside the upload folder. The schema already refuses separators, but a
  // file read is worth two checks.
  const resolved = path.resolve(filePath);
  if (!resolved.startsWith(path.resolve(uploadDir) + path.sep)) {
    throw new AgentError("INVALID_INPUT", "Invalid file name.");
  }
  if (!fs.existsSync(filePath)) throw new AgentError("FILE_NOT_FOUND", "That image is no longer on the server. Upload it again.");
  const mistral = getMistral();
  if (!mistral) throw new AgentError("MODEL_UNAVAILABLE", "The image model is not configured on this server.");
  try {
    const b64 = fs.readFileSync(filePath).toString("base64");
    const ext = path.extname(fileName).toLowerCase();
    const mime = ext === ".png" ? "image/png" : ext === ".webp" ? "image/webp" : "image/jpeg";
    const res = await mistral.chat.complete({
      model: "mistral-small-latest",
      messages: [
        {
          role: "user",
          content: [
            { type: "text", text: prompt || "Describe this image in detail." },
            { type: "image_url", imageUrl: `data:${mime};base64,${b64}` },
          ],
        },
      ],
      maxTokens: 600,
    });
    const content = res.choices?.[0]?.message?.content;
    if (!content) throw new AgentError("MODEL_UNAVAILABLE", "The image model returned an empty answer.");
    return { aiResponse: content };
  } catch (e) {
    if (e instanceof AgentError) throw e;
    console.warn("image-analyzer failed:", e.message?.slice(0,120));
    throw new AgentError("MODEL_UNAVAILABLE", "The image model is unavailable right now.");
  }
};
