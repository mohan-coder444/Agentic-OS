import { setTimeout } from "node:timers/promises";
import mongoose from "mongoose";

const connectDB = async () => {
  for (;;) {
    try {
      await mongoose.connect(process.env.MONGO_URI);
      console.log("DB connected");
      return;
    } catch (error) {
      console.warn("Auth database connection failed; retrying:", error.code ?? error.name);
      await setTimeout(3000);
    }
  }
};

export default connectDB;
